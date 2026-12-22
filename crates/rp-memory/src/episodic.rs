//! Site hints: short notes about a website learned from earlier runs ("the search box is in the
//! header", "prices load after a second").
//!
//! Each hint has a confidence that rises when a run that used it succeeds and falls when one
//! fails, and an expiry date. Hints are stored per domain in one JSON file and can be deleted
//! per domain. They are untrusted: see [`crate::hints`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// How long a hint lives without being confirmed.
pub const DEFAULT_TTL_MS: u64 = 30 * 24 * 3600 * 1000;
/// Hints below this confidence are not shown.
pub const MIN_CONFIDENCE: f64 = 0.3;
/// Confidence of a new hint.
pub const START_CONFIDENCE: f64 = 0.5;
/// Hints shown per domain.
pub const MAX_SHOWN: usize = 5;
/// Hints kept per domain.
const MAX_PER_DOMAIN: usize = 20;
const MAX_HINT_CHARS: usize = 300;

#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    #[error("site hints file {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("site hints file {path} is not valid: {source}")]
    Parse {
        path: PathBuf,
        source: serde_json::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SiteHint {
    pub text: String,
    pub confidence: f64,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub expires_ms: u64,
    #[serde(default)]
    pub successes: u32,
    #[serde(default)]
    pub failures: u32,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct FileFormat {
    version: u32,
    domains: BTreeMap<String, Vec<SiteHint>>,
}

/// The domain a URL belongs to, as hints are filed: the host, lowercase, without `www.`.
#[must_use]
pub fn domain_of(url: &str) -> Option<String> {
    let host = url::Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_owned();
    (!host.is_empty()).then_some(host)
}

/// Removes control characters and markup brackets and caps the length.
fn clean(text: &str) -> String {
    let t: String = text
        .chars()
        .map(|c| match c {
            c if c.is_control() => ' ',
            '<' | '>' => ' ',
            c => c,
        })
        .collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    t.chars().take(MAX_HINT_CHARS).collect()
}

fn same_text(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Site hints, kept in a JSON file (`<data dir>/memory/site-hints.json`).
pub struct HintStore {
    path: Option<PathBuf>,
    data: Mutex<FileFormat>,
    ttl_ms: u64,
}

impl HintStore {
    /// Opens the store at `path`; a missing file is an empty store.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, MemoryError> {
        let path = path.into();
        let data = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|source| MemoryError::Parse {
                path: path.clone(),
                source,
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileFormat::default(),
            Err(source) => return Err(MemoryError::Io { path, source }),
        };
        Ok(Self {
            path: Some(path),
            data: Mutex::new(data),
            ttl_ms: DEFAULT_TTL_MS,
        })
    }

    /// A store that is never written to disk (tests, `--no-memory` runs that still learn).
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            path: None,
            data: Mutex::new(FileFormat::default()),
            ttl_ms: DEFAULT_TTL_MS,
        }
    }

    #[must_use]
    pub fn with_ttl_ms(mut self, ttl_ms: u64) -> Self {
        self.ttl_ms = ttl_ms;
        self
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn save(&self, data: &FileFormat) -> Result<(), MemoryError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let io = |source| MemoryError::Io {
            path: path.clone(),
            source,
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(data).map_err(|source| MemoryError::Parse {
            path: path.clone(),
            source,
        })?;
        std::fs::write(&tmp, bytes).map_err(io)?;
        std::fs::rename(&tmp, path).map_err(io)
    }

    fn update<T>(&self, f: impl FnOnce(&mut FileFormat) -> T) -> Result<T, MemoryError> {
        let mut data = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        data.version = 1;
        let out = f(&mut data);
        self.save(&data)?;
        Ok(out)
    }

    /// The hints to show for a domain: not expired, confident enough, best first.
    #[must_use]
    pub fn hints_for(&self, domain: &str, now_ms: u64) -> Vec<SiteHint> {
        let data = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut list: Vec<SiteHint> = data
            .domains
            .get(domain)
            .into_iter()
            .flatten()
            .filter(|h| h.expires_ms > now_ms && h.confidence >= MIN_CONFIDENCE)
            .cloned()
            .collect();
        list.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
        list.truncate(MAX_SHOWN);
        list
    }

    /// Adds a hint learned from a successful run, or confirms an equal one.
    pub fn learn(&self, domain: &str, text: &str, now_ms: u64) -> Result<(), MemoryError> {
        let text = clean(text);
        if text.is_empty() {
            return Ok(());
        }
        let ttl = self.ttl_ms;
        self.update(|data| {
            let list = data.domains.entry(domain.to_owned()).or_default();
            if let Some(h) = list.iter_mut().find(|h| same_text(&h.text, &text)) {
                h.confidence += (1.0 - h.confidence) * 0.3;
                h.successes += 1;
                h.updated_ms = now_ms;
                h.expires_ms = now_ms + ttl;
                return;
            }
            list.push(SiteHint {
                text,
                confidence: START_CONFIDENCE,
                created_ms: now_ms,
                updated_ms: now_ms,
                expires_ms: now_ms + ttl,
                successes: 0,
                failures: 0,
            });
            if list.len() > MAX_PER_DOMAIN {
                list.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
                list.truncate(MAX_PER_DOMAIN);
            }
        })
    }

    /// Records the end of a run that was shown `shown` hints for `domain`.
    pub fn record_outcome(
        &self,
        domain: &str,
        shown: &[SiteHint],
        success: bool,
        now_ms: u64,
    ) -> Result<(), MemoryError> {
        if shown.is_empty() {
            return Ok(());
        }
        let ttl = self.ttl_ms;
        self.update(|data| {
            let Some(list) = data.domains.get_mut(domain) else {
                return;
            };
            for h in list
                .iter_mut()
                .filter(|h| shown.iter().any(|s| s.text == h.text))
            {
                h.updated_ms = now_ms;
                if success {
                    h.confidence += (1.0 - h.confidence) * 0.2;
                    h.successes += 1;
                    h.expires_ms = now_ms + ttl;
                } else {
                    h.confidence *= 0.6;
                    h.failures += 1;
                }
            }
            list.retain(|h| h.confidence >= MIN_CONFIDENCE / 2.0);
        })
    }

    /// Deletes every hint of a domain. Returns how many were deleted.
    pub fn forget_domain(&self, domain: &str) -> Result<usize, MemoryError> {
        self.update(|data| data.domains.remove(domain).map_or(0, |l| l.len()))
    }

    /// Deletes expired hints. Returns how many were deleted.
    pub fn purge_expired(&self, now_ms: u64) -> Result<usize, MemoryError> {
        self.update(|data| {
            let mut n = 0;
            for list in data.domains.values_mut() {
                let before = list.len();
                list.retain(|h| h.expires_ms > now_ms);
                n += before - list.len();
            }
            data.domains.retain(|_, l| !l.is_empty());
            n
        })
    }

    /// Every domain with its hints.
    #[must_use]
    pub fn list(&self) -> BTreeMap<String, Vec<SiteHint>> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .domains
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 3600 * 1000;

    #[test]
    fn domains_drop_www_and_case() {
        assert_eq!(
            domain_of("https://WWW.Example.com/a?b").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            domain_of("http://127.0.0.1:8080/").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(domain_of("about:blank"), None);
        assert_eq!(domain_of("not a url"), None);
    }

    #[test]
    fn hints_gain_and_lose_confidence() {
        let s = HintStore::in_memory();
        s.learn("shop.vn", "Giá hiện sau 1 giây", 0).unwrap();
        s.learn("shop.vn", "giá hiện sau 1 giây", 10).unwrap();
        let shown = s.hints_for("shop.vn", 20);
        assert_eq!(shown.len(), 1, "equal text is confirmed, not duplicated");
        assert!(shown[0].confidence > START_CONFIDENCE);

        let before = shown[0].confidence;
        s.record_outcome("shop.vn", &shown, false, 30).unwrap();
        s.record_outcome("shop.vn", &shown, false, 31).unwrap();
        let after = s.list()["shop.vn"][0].confidence;
        assert!(after < before * 0.4);
        assert!(
            s.hints_for("shop.vn", 40).is_empty(),
            "below the threshold, a hint is no longer shown"
        );
        s.record_outcome("shop.vn", &shown, false, 50).unwrap();
        assert!(
            s.list().get("shop.vn").is_none_or(Vec::is_empty),
            "a hint that keeps failing is deleted"
        );
    }

    #[test]
    fn hints_expire_and_are_purged() {
        let s = HintStore::in_memory().with_ttl_ms(DAY);
        s.learn("a.vn", "x", 0).unwrap();
        s.learn("b.vn", "y", DAY / 2).unwrap();
        assert_eq!(s.hints_for("a.vn", DAY - 1).len(), 1);
        assert!(s.hints_for("a.vn", DAY).is_empty());
        assert_eq!(s.purge_expired(DAY).unwrap(), 1);
        assert_eq!(s.list().keys().collect::<Vec<_>>(), ["b.vn"]);
    }

    #[test]
    fn a_domain_can_be_forgotten_and_the_file_survives_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory/site-hints.json");
        let s = HintStore::open(&path).unwrap();
        s.learn("a.vn", "Nút tìm kiếm ở đầu trang", 0).unwrap();
        s.learn("a.vn", "Danh sách có 3 trang", 0).unwrap();
        s.learn("b.vn", "<b>Login</b> needed\nfor prices", 0)
            .unwrap();
        drop(s);

        let s = HintStore::open(&path).unwrap();
        assert_eq!(s.hints_for("a.vn", 1).len(), 2);
        assert_eq!(
            s.hints_for("b.vn", 1)[0].text,
            "b Login /b needed for prices",
            "markup brackets and line breaks are removed"
        );
        assert_eq!(s.forget_domain("a.vn").unwrap(), 2);
        drop(s);
        let s = HintStore::open(&path).unwrap();
        assert!(s.hints_for("a.vn", 1).is_empty());
        assert_eq!(s.hints_for("b.vn", 1).len(), 1);
    }

    #[test]
    fn at_most_five_hints_are_shown_best_first() {
        let s = HintStore::in_memory();
        for i in 0..8 {
            s.learn("a.vn", &format!("hint {i}"), 0).unwrap();
        }
        s.learn("a.vn", "hint 6", 1).unwrap();
        let shown = s.hints_for("a.vn", 2);
        assert_eq!(shown.len(), MAX_SHOWN);
        assert_eq!(shown[0].text, "hint 6");
    }
}
