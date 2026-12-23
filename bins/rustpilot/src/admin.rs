//! `rustpilot user`, `token`, `secret` and `audit`: accounts and API tokens of the server,
//! the secrets vault, and the audit log.
//!
//! Passwords, token secrets and secret values are read without echo from the terminal, or
//! from standard input when it is not a terminal (`echo … | rustpilot secret set …`). They
//! are never taken as arguments, which would leave them in the shell history.

use std::io::{IsTerminal as _, Read as _};
use std::path::PathBuf;

use anyhow::{Context as _, bail};
use clap::{Args, Subcommand};
use rp_policy::Vault;
use rp_protocol::Role;
use rp_server::auth::{check_password, hash_password, valid_username};
use rp_store::{NewToken, Store, sha256_hex};
use secrecy::{ExposeSecret as _, SecretString};

#[derive(Debug, Args)]
pub struct DataDir {
    /// The server's data folder.
    #[arg(long, default_value = "rustpilot-data")]
    pub data_dir: PathBuf,
    /// The server's database, when it is not SQLite in --data-dir (`postgres://…`).
    #[arg(long, env = "RP_DATABASE_URL", hide_env_values = true)]
    pub database_url: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum UserCommand {
    /// Create an account (the password is asked for).
    Add {
        name: String,
        #[arg(long, default_value = "operator", value_parser = parse_role)]
        role: Role,
        #[command(flatten)]
        dir: DataDir,
    },
    /// List the accounts.
    List(DataDir),
    /// Change an account's password; its sessions end.
    Passwd {
        name: String,
        #[command(flatten)]
        dir: DataDir,
    },
    /// Change an account's role.
    Role {
        name: String,
        #[arg(value_parser = parse_role)]
        role: Role,
        #[command(flatten)]
        dir: DataDir,
    },
    /// Delete an account with its sessions and tokens.
    Remove {
        name: String,
        #[command(flatten)]
        dir: DataDir,
    },
}

#[derive(Debug, Subcommand)]
pub enum TokenCommand {
    /// Create an API token for a user; the secret is printed once.
    Create {
        user: String,
        /// What the token is for.
        #[arg(long)]
        name: String,
        /// At most the user's role; the user's role by default.
        #[arg(long, value_parser = parse_role)]
        role: Option<Role>,
        #[command(flatten)]
        dir: DataDir,
    },
    /// List live tokens (never their secrets).
    List(DataDir),
    /// Revoke a token by id.
    Revoke {
        id: String,
        #[command(flatten)]
        dir: DataDir,
    },
}

#[derive(Debug, Args)]
pub struct VaultFile {
    /// The vault. Its passphrase comes from RP_VAULT_PASSPHRASE, or is asked for.
    #[arg(long, default_value = "rustpilot-data/secrets.vault")]
    pub vault: PathBuf,
}

#[derive(Debug, Subcommand)]
pub enum SecretCommand {
    /// Add or replace a secret (the value is asked for). The agent types it as
    /// `{{secret:NAME}}`, and only on the given domains.
    Set {
        name: String,
        /// A domain it may be typed on, like `github.com` or `*.github.com`; repeatable.
        #[arg(long = "domain", required = true)]
        domains: Vec<String>,
        #[command(flatten)]
        file: VaultFile,
    },
    /// List the secrets' names and domains (never their values).
    List(VaultFile),
    /// Delete a secret.
    Rm {
        name: String,
        #[command(flatten)]
        file: VaultFile,
    },
}

#[derive(Debug, Subcommand)]
pub enum AuditCommand {
    /// Check that no line of the audit log was changed.
    Verify(DataDir),
    /// Write the audit log as CSV to standard output.
    Export(DataDir),
}

#[derive(Debug, Subcommand)]
pub enum DbCommand {
    /// Copy the SQLite database and the stored files while the server runs; the copy opens
    /// as a data folder. PostgreSQL is backed up with pg_dump (docs/runbooks/backup.md).
    Backup {
        /// A folder that has no backup in it yet.
        to: PathBuf,
        #[command(flatten)]
        dir: DataDir,
    },
    /// Take the schema back to an older release's (`rustpilot db downgrade --to 2`), before
    /// running that release. Stop the server first: what the newer schema added is deleted.
    Downgrade {
        /// The migration to keep (1, 2, …; 0 removes every table).
        #[arg(long)]
        to: i64,
        /// Confirm that the data in the removed tables and columns may be lost.
        #[arg(long)]
        yes: bool,
        #[command(flatten)]
        dir: DataDir,
    },
}

fn parse_role(s: &str) -> Result<Role, String> {
    Role::parse(s).ok_or_else(|| format!("unknown role `{s}` (viewer, operator, admin)"))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Reads a secret: without echo from a terminal, else the whole of standard input.
fn read_secret(prompt: &str) -> anyhow::Result<SecretString> {
    let value = if std::io::stdin().is_terminal() {
        rpassword::prompt_password(prompt).context("reading from the terminal")?
    } else {
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .context("reading standard input")?;
        s.trim_end_matches(['\r', '\n']).to_owned()
    };
    if value.is_empty() {
        bail!("nothing was entered");
    }
    Ok(SecretString::from(value))
}

fn new_password() -> anyhow::Result<SecretString> {
    let p = read_secret("Password (12 characters or more): ")?;
    check_password(p.expose_secret()).map_err(anyhow::Error::msg)?;
    if std::io::stdin().is_terminal() {
        let again = read_secret("The same password again: ")?;
        if again.expose_secret() != p.expose_secret() {
            bail!("the passwords differ");
        }
    }
    Ok(p)
}

async fn open(dir: &DataDir) -> anyhow::Result<Store> {
    match &dir.database_url {
        Some(url) => {
            let blobs = rp_store::LocalBlobs::new(dir.data_dir.join("artifacts"))?;
            Store::connect(url, std::sync::Arc::new(blobs))
                .await
                .with_context(|| format!("opening {}", rp_server::redact_url(url)))
        }
        None => Store::open(&dir.data_dir)
            .await
            .with_context(|| format!("opening {}", dir.data_dir.display())),
    }
}

pub async fn user(cmd: UserCommand) -> anyhow::Result<bool> {
    match cmd {
        UserCommand::Add { name, role, dir } => {
            if !valid_username(&name) {
                bail!("a user name has 1–64 letters, digits, `.`, `_` or `-`");
            }
            let store = open(&dir).await?;
            if store.user(&name).await?.is_some() {
                bail!("there is already a user `{name}`");
            }
            let password = new_password()?;
            let hash = hash_password(password.expose_secret()).map_err(anyhow::Error::msg)?;
            store.create_user(&name, &hash, role, now_ms()).await?;
            store
                .audit(
                    now_ms(),
                    "cli",
                    "user.created",
                    None,
                    &format!("{name} ({})", role.as_str()),
                )
                .await?;
            println!("Created {name} with the {} role.", role.as_str());
        }
        UserCommand::List(dir) => {
            let store = open(&dir).await?;
            let users = store.users().await?;
            if users.is_empty() {
                println!("No users. Create one with `rustpilot user add <name> --role admin`.");
            }
            for u in users {
                let off = if u.disabled { " (disabled)" } else { "" };
                println!("{}\t{}{off}", u.username, u.role.as_str());
            }
        }
        UserCommand::Passwd { name, dir } => {
            let store = open(&dir).await?;
            if store.user(&name).await?.is_none() {
                bail!("there is no user `{name}`");
            }
            let password = new_password()?;
            let hash = hash_password(password.expose_secret()).map_err(anyhow::Error::msg)?;
            store.set_password(&name, &hash).await?;
            store
                .audit(now_ms(), "cli", "user.password_changed", None, &name)
                .await?;
            println!("Changed the password of {name}; their sessions have ended.");
        }
        UserCommand::Role { name, role, dir } => {
            let store = open(&dir).await?;
            if !store.set_role(&name, role).await? {
                bail!("there is no user `{name}`");
            }
            store
                .audit(
                    now_ms(),
                    "cli",
                    "user.role_changed",
                    None,
                    &format!("{name} → {}", role.as_str()),
                )
                .await?;
            println!("{name} now has the {} role.", role.as_str());
        }
        UserCommand::Remove { name, dir } => {
            let store = open(&dir).await?;
            if !store.delete_user(&name).await? {
                bail!("there is no user `{name}`");
            }
            store
                .audit(now_ms(), "cli", "user.removed", None, &name)
                .await?;
            println!("Deleted {name} with their sessions and tokens.");
        }
    }
    Ok(true)
}

pub async fn token(cmd: TokenCommand) -> anyhow::Result<bool> {
    match cmd {
        TokenCommand::Create {
            user,
            name,
            role,
            dir,
        } => {
            let store = open(&dir).await?;
            let Some(u) = store.user(&user).await? else {
                bail!("there is no user `{user}`");
            };
            let role = role.unwrap_or(u.role);
            if !u.role.allows(role) {
                bail!(
                    "a token of {user} can have at most the {} role",
                    u.role.as_str()
                );
            }
            let mut raw = [0u8; 32];
            getrandom::fill(&mut raw).map_err(|e| anyhow::anyhow!("random: {e}"))?;
            let secret = format!(
                "rpt_{}",
                base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, raw)
            );
            let id = uuid::Uuid::now_v7().to_string();
            store
                .create_token(&NewToken {
                    id: &id,
                    name: &name,
                    username: &user,
                    role,
                    token_sha256: &sha256_hex(secret.as_bytes()),
                    created_ms: now_ms(),
                })
                .await?;
            store
                .audit(
                    now_ms(),
                    "cli",
                    "token.created",
                    None,
                    &format!("token {name} ({id}) of {user} with role {}", role.as_str()),
                )
                .await?;
            eprintln!(
                "Token {id} for {user} ({}). It is shown only now:",
                role.as_str()
            );
            println!("{secret}");
        }
        TokenCommand::List(dir) => {
            let store = open(&dir).await?;
            for t in store.tokens(None).await? {
                println!("{}\t{}\t{}\t{}", t.id, t.username, t.role.as_str(), t.name);
            }
        }
        TokenCommand::Revoke { id, dir } => {
            let store = open(&dir).await?;
            if !store.revoke_token(&id, None, now_ms()).await? {
                bail!("there is no live token `{id}`");
            }
            store
                .audit(
                    now_ms(),
                    "cli",
                    "token.revoked",
                    None,
                    &format!("token {id}"),
                )
                .await?;
            println!("Revoked {id}.");
        }
    }
    Ok(true)
}

/// The vault passphrase: RP_VAULT_PASSPHRASE, else asked for.
pub fn vault_passphrase() -> anyhow::Result<SecretString> {
    match std::env::var("RP_VAULT_PASSPHRASE") {
        Ok(p) if !p.is_empty() => Ok(SecretString::from(p)),
        _ if std::io::stdin().is_terminal() => Ok(SecretString::from(
            rpassword::prompt_password("Vault passphrase: ")
                .context("reading from the terminal")?,
        )),
        _ => bail!("set RP_VAULT_PASSPHRASE to open the vault"),
    }
}

pub fn secret(cmd: SecretCommand) -> anyhow::Result<bool> {
    match cmd {
        SecretCommand::Set {
            name,
            domains,
            file,
        } => {
            let pass = vault_passphrase()?;
            let mut vault = Vault::open_or_create(&file.vault, &pass)?;
            let value = read_secret(&format!("Value of {name}: "))?;
            vault.set(&name, &value, &domains)?;
            println!(
                "Saved {name} for {}. The agent can type it as {}.",
                domains.join(", "),
                rp_policy::secrets::placeholder(&name)
            );
        }
        SecretCommand::List(file) => {
            let vault = Vault::open(&file.vault, &vault_passphrase()?)?;
            for s in vault.list() {
                println!("{}\t{}", s.name, s.domains.join(", "));
            }
        }
        SecretCommand::Rm { name, file } => {
            let mut vault = Vault::open(&file.vault, &vault_passphrase()?)?;
            if !vault.remove(&name)? {
                bail!("there is no secret `{name}`");
            }
            println!("Deleted {name}.");
        }
    }
    Ok(true)
}

pub async fn audit(cmd: AuditCommand) -> anyhow::Result<bool> {
    match cmd {
        AuditCommand::Verify(dir) => {
            let store = open(&dir).await?;
            match store.verify_audit().await? {
                None => {
                    println!("The audit log is intact.");
                    Ok(true)
                }
                Some(id) => {
                    eprintln!("The audit log was changed at line {id} or just before it.");
                    Ok(false)
                }
            }
        }
        AuditCommand::Export(dir) => {
            let store = open(&dir).await?;
            println!("id,ts_ms,actor,action,task_id,detail");
            let mut after = 0;
            loop {
                let page = store.audit_after(after, 1000).await?;
                for e in &page {
                    print!("{}", rp_server::audit_csv_line(e));
                    after = e.id;
                }
                if page.len() < 1000 {
                    return Ok(true);
                }
            }
        }
    }
}

pub async fn db(cmd: DbCommand) -> anyhow::Result<bool> {
    match cmd {
        DbCommand::Backup { to, dir } => {
            let store = open(&dir).await?;
            store
                .backup(&to)
                .await
                .with_context(|| format!("backing up to {}", to.display()))?;
            println!(
                "Backed up schema {} to {}. To restore, stop the server and use that folder as --data-dir.",
                store.schema_version().await?,
                to.display()
            );
            Ok(true)
        }
        DbCommand::Downgrade { to, yes, dir } => {
            if !yes {
                bail!(
                    "this deletes what migrations after {to} added; back up first, then add --yes"
                );
            }
            let store = open(&dir).await?;
            let from = store.schema_version().await?;
            store.downgrade(to).await?;
            println!(
                "Schema taken from {from} back to {}.",
                store.schema_version().await?
            );
            Ok(true)
        }
    }
}
