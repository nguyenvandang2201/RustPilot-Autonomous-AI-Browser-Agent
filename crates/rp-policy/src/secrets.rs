//! The secrets vault: values the agent may type without ever seeing them.
//!
//! The model writes `{{secret:github_password}}`; the executor asks the vault for the value
//! while typing, and the vault gives it only on a page whose host is one of the domains the
//! secret is bound to. Values never enter the conversation, events, logs or traces.
//!
//! The file is JSON. Each value is encrypted with ChaCha20-Poly1305 (the secret's name is the
//! associated data, so values cannot be swapped between names) under a key derived from a
//! passphrase with Argon2id. The CLI takes the passphrase from `RP_VAULT_PASSPHRASE` or asks
//! for it on the terminal.

use std::path::{Path, PathBuf};

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rp_core::{Revealed, Secrets};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::net;

const FORMAT: u32 = 1;
const CHECK_TEXT: &[u8] = b"rustpilot-vault-v1";
const CHECK_NAME: &[u8] = b"\0check";
/// Argon2id cost (OWASP's minimum: 19 MiB, 2 passes).
const KDF_M_KIB: u32 = 19 * 1024;
const KDF_T: u32 = 2;
const KDF_P: u32 = 1;
const MAX_NAME: usize = 64;

const PREFIX: &str = "{{secret:";
const SUFFIX: &str = "}}";

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("cannot read or write the vault {path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
    #[error("the vault {0} is damaged or not a RustPilot vault")]
    Format(String),
    #[error("wrong passphrase for the vault")]
    WrongPassphrase,
    #[error("invalid secret name `{0}`: use 1–64 letters, digits, `_`, `-` or `.`")]
    BadName(String),
    #[error("a secret needs at least one domain it may be used on")]
    NoDomain,
    #[error("the system has no random numbers: {0}")]
    Random(String),
    #[error("encryption failed")]
    Crypto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Kdf {
    alg: String,
    m_kib: u32,
    t: u32,
    p: u32,
    salt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    name: String,
    domains: Vec<String>,
    nonce: String,
    data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VaultFile {
    format: u32,
    kdf: Kdf,
    check: Entry,
    secrets: Vec<Entry>,
}

/// A secret's name and the domains it may be typed on (never its value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretInfo {
    pub name: String,
    pub domains: Vec<String>,
}

pub struct Vault {
    path: PathBuf,
    key: Zeroizing<[u8; 32]>,
    file: VaultFile,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vault")
            .field("path", &self.path)
            .field("secrets", &self.file.secrets.len())
            .finish_non_exhaustive()
    }
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

fn random<const N: usize>() -> Result<[u8; N], VaultError> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|e| VaultError::Random(e.to_string()))?;
    Ok(out)
}

fn io_err(path: &Path) -> impl Fn(std::io::Error) -> VaultError + '_ {
    move |source| VaultError::Io {
        path: path.display().to_string(),
        source,
    }
}

fn derive(passphrase: &SecretString, kdf: &Kdf) -> Result<Zeroizing<[u8; 32]>, VaultError> {
    let bad = || VaultError::Format("unsupported key derivation".into());
    if kdf.alg != "argon2id" {
        return Err(bad());
    }
    let salt = b64().decode(&kdf.salt).map_err(|_| bad())?;
    let params = Params::new(kdf.m_kib, kdf.t, kdf.p, Some(32)).map_err(|_| bad())?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.expose_secret().as_bytes(), &salt, key.as_mut())
        .map_err(|_| bad())?;
    Ok(key)
}

/// Whether a secret name is valid.
#[must_use]
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// The placeholder for a secret name.
#[must_use]
pub fn placeholder(name: &str) -> String {
    format!("{PREFIX}{name}{SUFFIX}")
}

/// The names of the placeholders in `text`, in order (invalid names included, so they can
/// be reported).
#[must_use]
pub fn placeholders(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(PREFIX) {
        let after = &rest[start + PREFIX.len()..];
        let Some(end) = after.find(SUFFIX) else { break };
        out.push(&after[..end]);
        rest = &after[end + SUFFIX.len()..];
    }
    out
}

impl Vault {
    fn cipher(&self) -> ChaCha20Poly1305 {
        ChaCha20Poly1305::new(Key::from_slice(self.key.as_ref()))
    }

    fn seal(&self, name: &[u8], value: &[u8]) -> Result<(String, String), VaultError> {
        let nonce = random::<12>()?;
        let data = self
            .cipher()
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: value,
                    aad: name,
                },
            )
            .map_err(|_| VaultError::Crypto)?;
        Ok((b64().encode(nonce), b64().encode(data)))
    }

    fn open_entry(&self, name: &[u8], e: &Entry) -> Result<Zeroizing<Vec<u8>>, VaultError> {
        let damaged = || VaultError::Format(self.path.display().to_string());
        let nonce = b64().decode(&e.nonce).map_err(|_| damaged())?;
        let data = b64().decode(&e.data).map_err(|_| damaged())?;
        if nonce.len() != 12 {
            return Err(damaged());
        }
        self.cipher()
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &data,
                    aad: name,
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| VaultError::WrongPassphrase)
    }

    /// Creates an empty vault at `path` (which must not exist yet).
    pub fn create(path: &Path, passphrase: &SecretString) -> Result<Self, VaultError> {
        let kdf = Kdf {
            alg: "argon2id".into(),
            m_kib: KDF_M_KIB,
            t: KDF_T,
            p: KDF_P,
            salt: b64().encode(random::<16>()?),
        };
        let key = derive(passphrase, &kdf)?;
        let mut vault = Self {
            path: path.to_path_buf(),
            key,
            file: VaultFile {
                format: FORMAT,
                kdf,
                check: Entry {
                    name: String::new(),
                    domains: Vec::new(),
                    nonce: String::new(),
                    data: String::new(),
                },
                secrets: Vec::new(),
            },
        };
        let (nonce, data) = vault.seal(CHECK_NAME, CHECK_TEXT)?;
        vault.file.check.nonce = nonce;
        vault.file.check.data = data;
        vault.save()?;
        Ok(vault)
    }

    /// Opens the vault at `path`; fails on a wrong passphrase.
    pub fn open(path: &Path, passphrase: &SecretString) -> Result<Self, VaultError> {
        let text = std::fs::read_to_string(path).map_err(io_err(path))?;
        let file: VaultFile = serde_json::from_str(&text)
            .map_err(|_| VaultError::Format(path.display().to_string()))?;
        if file.format != FORMAT {
            return Err(VaultError::Format(path.display().to_string()));
        }
        let key = derive(passphrase, &file.kdf)?;
        let vault = Self {
            path: path.to_path_buf(),
            key,
            file,
        };
        let check = vault.open_entry(CHECK_NAME, &vault.file.check)?;
        if check.as_slice() != CHECK_TEXT {
            return Err(VaultError::WrongPassphrase);
        }
        Ok(vault)
    }

    /// Opens the vault, or creates it when the file does not exist.
    pub fn open_or_create(path: &Path, passphrase: &SecretString) -> Result<Self, VaultError> {
        if path.exists() {
            Self::open(path, passphrase)
        } else {
            Self::create(path, passphrase)
        }
    }

    fn save(&self) -> Result<(), VaultError> {
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(io_err(dir))?;
        }
        let text = serde_json::to_string_pretty(&self.file)
            .map_err(|_| VaultError::Format(self.path.display().to_string()))?;
        let tmp = self.path.with_extension("tmp");
        write_private(&tmp, text.as_bytes()).map_err(io_err(&tmp))?;
        std::fs::rename(&tmp, &self.path).map_err(io_err(&self.path))?;
        Ok(())
    }

    /// Adds or replaces a secret, bound to `domains` (patterns like `*.github.com`).
    pub fn set(
        &mut self,
        name: &str,
        value: &SecretString,
        domains: &[String],
    ) -> Result<(), VaultError> {
        if !valid_name(name) {
            return Err(VaultError::BadName(name.to_owned()));
        }
        let domains: Vec<String> = domains
            .iter()
            .map(|d| d.trim().to_ascii_lowercase())
            .filter(|d| !d.is_empty())
            .collect();
        if domains.is_empty() {
            return Err(VaultError::NoDomain);
        }
        let (nonce, data) = self.seal(name.as_bytes(), value.expose_secret().as_bytes())?;
        let entry = Entry {
            name: name.to_owned(),
            domains,
            nonce,
            data,
        };
        match self.file.secrets.iter_mut().find(|e| e.name == name) {
            Some(e) => *e = entry,
            None => self.file.secrets.push(entry),
        }
        self.file.secrets.sort_by(|a, b| a.name.cmp(&b.name));
        self.save()
    }

    /// Removes a secret; false when there was none.
    pub fn remove(&mut self, name: &str) -> Result<bool, VaultError> {
        let before = self.file.secrets.len();
        self.file.secrets.retain(|e| e.name != name);
        if self.file.secrets.len() == before {
            return Ok(false);
        }
        self.save()?;
        Ok(true)
    }

    #[must_use]
    pub fn list(&self) -> Vec<SecretInfo> {
        self.file
            .secrets
            .iter()
            .map(|e| SecretInfo {
                name: e.name.clone(),
                domains: e.domains.clone(),
            })
            .collect()
    }

    /// The value of a secret if it may be used on `host`.
    fn value_for(&self, name: &str, host: &str) -> Result<Zeroizing<String>, String> {
        let Some(e) = self.file.secrets.iter().find(|e| e.name == name) else {
            return Err(format!(
                "there is no secret named `{name}`; the user can add it with `rustpilot secret set {name}`"
            ));
        };
        if !e.domains.iter().any(|d| net::domain_matches(d, host)) {
            return Err(format!(
                "the secret `{name}` may only be used on {}, not on {host}",
                e.domains.join(", ")
            ));
        }
        let bytes = self
            .open_entry(name.as_bytes(), e)
            .map_err(|e| e.to_string())?;
        String::from_utf8(bytes.to_vec())
            .map(Zeroizing::new)
            .map_err(|_| format!("the secret `{name}` is not text"))
    }
}

impl Secrets for Vault {
    fn reveal(&self, text: &str, host: &str) -> Result<Revealed, String> {
        let names = placeholders(text);
        if names.is_empty() {
            return Ok(Revealed {
                text: text.to_owned(),
                values: Vec::new(),
            });
        }
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let mut out = text.to_owned();
        let mut values = Vec::new();
        for name in names {
            if !valid_name(name) {
                return Err(format!("`{name}` is not a valid secret name"));
            }
            let value = self.value_for(name, &host)?;
            out = out.replace(&placeholder(name), value.as_str());
            values.push(value.to_string());
        }
        Ok(Revealed { text: out, values })
    }
}

/// Writes a file only its owner can read (on Unix; Windows keeps the folder's ACL).
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "rp-vault-{name}-{}-{}.json",
            std::process::id(),
            rp_core::TaskId::new()
        ))
    }

    fn pass(s: &str) -> SecretString {
        SecretString::from(s.to_owned())
    }

    #[test]
    fn secrets_are_bound_to_their_domains() {
        let path = temp_path("bind");
        let mut v = Vault::create(&path, &pass("correct horse")).unwrap();
        v.set(
            "github_password",
            &pass("hunter2-XYZ"),
            &["github.com".into(), "*.github.com".into()],
        )
        .unwrap();
        let r = v
            .reveal("{{secret:github_password}}", "github.com")
            .unwrap();
        assert_eq!(r.text, "hunter2-XYZ");
        assert_eq!(r.values, vec!["hunter2-XYZ".to_owned()]);
        assert!(
            v.reveal("{{secret:github_password}}", "api.github.com")
                .is_ok()
        );
        let err = v
            .reveal("{{secret:github_password}}", "github.com.evil.test")
            .unwrap_err();
        assert!(err.contains("may only be used on"), "{err}");
        assert!(!err.contains("hunter2"));
        assert!(v.reveal("{{secret:nope}}", "github.com").is_err());
        assert_eq!(v.reveal("plain text", "a.b").unwrap().text, "plain text");

        // The file holds no value in clear, and only the right passphrase opens it.
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("hunter2"));
        assert!(matches!(
            Vault::open(&path, &pass("wrong")),
            Err(VaultError::WrongPassphrase)
        ));
        let again = Vault::open(&path, &pass("correct horse")).unwrap();
        assert_eq!(again.list()[0].name, "github_password");
        assert!(format!("{again:?}").contains("secrets: 1"));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn names_and_domains_are_checked() {
        let path = temp_path("names");
        let mut v = Vault::create(&path, &pass("p")).unwrap();
        assert!(matches!(
            v.set("bad name", &pass("x"), &["a.b".into()]),
            Err(VaultError::BadName(_))
        ));
        assert!(matches!(
            v.set("ok", &pass("x"), &[]),
            Err(VaultError::NoDomain)
        ));
        v.set("ok", &pass("x"), &["a.b".into()]).unwrap();
        assert!(v.remove("ok").unwrap());
        assert!(!v.remove("ok").unwrap());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn swapped_values_do_not_decrypt() {
        let path = temp_path("swap");
        let mut v = Vault::create(&path, &pass("p")).unwrap();
        v.set("a", &pass("value-a"), &["x.test".into()]).unwrap();
        v.set("b", &pass("value-b"), &["x.test".into()]).unwrap();
        let (da, db) = (
            v.file.secrets[0].data.clone(),
            v.file.secrets[1].data.clone(),
        );
        let (na, nb) = (
            v.file.secrets[0].nonce.clone(),
            v.file.secrets[1].nonce.clone(),
        );
        v.file.secrets[0].data = db;
        v.file.secrets[0].nonce = nb;
        v.file.secrets[1].data = da;
        v.file.secrets[1].nonce = na;
        assert!(v.reveal("{{secret:a}}", "x.test").is_err());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn placeholders_are_found() {
        assert_eq!(
            placeholders("user {{secret:u}} pass {{secret:p.w-1}} {{secret:"),
            vec!["u", "p.w-1"]
        );
        assert!(placeholders("{{ secret }}").is_empty());
    }
}
