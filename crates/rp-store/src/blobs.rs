//! Where artifact bytes live: a folder on disk (one node) or an S3 bucket (several nodes).
//!
//! Keys are made by the store (`ab/abcdef…`, the content's SHA-256), so a key names its
//! content: writing it again writes the same bytes.

use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

use sha2::{Digest as _, Sha256};

/// A key-value store of files.
#[async_trait::async_trait]
pub trait Blobs: Send + Sync + fmt::Debug {
    /// Stores `bytes` under `key`, replacing what was there.
    async fn put(&self, key: &str, bytes: &[u8]) -> io::Result<()>;
    /// The bytes under `key`, or `None`.
    async fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>>;
    /// Removes `key`; a key that is not there is not an error.
    async fn delete(&self, key: &str) -> io::Result<()>;
    async fn exists(&self, key: &str) -> io::Result<bool>;
    /// The folder the files are in, when they are on this machine (for backups).
    fn local_root(&self) -> Option<&Path> {
        None
    }
}

fn bad_key(key: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("bad blob key {key:?}"))
}

/// Keys are relative paths of plain segments: nothing that climbs out of the root.
fn check_key(key: &str) -> io::Result<()> {
    let plain = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && !s.contains(['\\', ':', '\0'])
            && matches!(Path::new(s).components().next(), Some(Component::Normal(_)))
    };
    if !key.split('/').all(plain) {
        return Err(bad_key(key));
    }
    Ok(())
}

// ---- files on disk ---------------------------------------------------------------------

/// Files in a folder; a file is written to a temporary name and renamed, so a reader never
/// sees half of one.
#[derive(Debug, Clone)]
pub struct LocalBlobs {
    root: PathBuf,
}

impl LocalBlobs {
    pub fn new(root: PathBuf) -> io::Result<Self> {
        std::fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    fn path(&self, key: &str) -> io::Result<PathBuf> {
        check_key(key)?;
        Ok(self.root.join(key))
    }
}

#[async_trait::async_trait]
impl Blobs for LocalBlobs {
    async fn put(&self, key: &str, bytes: &[u8]) -> io::Result<()> {
        let target = self.path(key)?;
        let dir = target.parent().map(Path::to_path_buf).unwrap_or_default();
        let tmp = dir.join(format!(
            ".{}.{}.tmp",
            target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("blob"),
            uuid::Uuid::now_v7()
        ));
        let data = bytes.to_vec();
        tokio::task::spawn_blocking(move || -> io::Result<()> {
            std::fs::create_dir_all(&dir)?;
            std::fs::write(&tmp, data)?;
            std::fs::rename(&tmp, &target).inspect_err(|_| {
                let _ = std::fs::remove_file(&tmp);
            })
        })
        .await
        .map_err(|e| io::Error::other(e.to_string()))?
    }

    async fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        match tokio::fs::read(self.path(key)?).await {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn delete(&self, key: &str) -> io::Result<()> {
        match tokio::fs::remove_file(self.path(key)?).await {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    async fn exists(&self, key: &str) -> io::Result<bool> {
        tokio::fs::try_exists(self.path(key)?).await
    }

    fn local_root(&self) -> Option<&Path> {
        Some(&self.root)
    }
}

// ---- S3 --------------------------------------------------------------------------------

/// Where an S3 bucket is and how to sign for it.
#[derive(Clone)]
pub struct S3Config {
    /// `https://s3.<region>.amazonaws.com` when `None`; otherwise an S3-compatible server
    /// (MinIO, versitygw, …), addressed path-style.
    pub endpoint: Option<String>,
    pub region: String,
    pub bucket: String,
    /// Put before every key, e.g. `artifacts/`.
    pub prefix: String,
    pub access_key: String,
    pub secret_key: String,
}

impl fmt::Debug for S3Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Config")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("access_key", &self.access_key)
            .finish_non_exhaustive()
    }
}

/// Objects in an S3 bucket, signed with AWS Signature Version 4.
#[derive(Debug, Clone)]
pub struct S3Blobs {
    config: S3Config,
    http: reqwest::Client,
    /// `scheme://host[:port]`.
    base: String,
    host: String,
    /// Path-style: the bucket is the first path segment.
    path_style: bool,
}

impl S3Blobs {
    pub fn new(config: S3Config) -> io::Result<Self> {
        let (base, path_style) = match &config.endpoint {
            Some(e) => (e.trim_end_matches('/').to_owned(), true),
            None => (
                format!(
                    "https://{}.s3.{}.amazonaws.com",
                    config.bucket, config.region
                ),
                false,
            ),
        };
        let host = base
            .split_once("://")
            .map(|(_, h)| h)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "the S3 endpoint has no scheme")
            })?
            .split('/')
            .next()
            .unwrap_or_default()
            .to_owned();
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(io::Error::other)?;
        Ok(Self {
            config,
            http,
            base,
            host,
            path_style,
        })
    }

    fn object_path(&self, key: &str) -> String {
        let key = format!("{}{key}", self.config.prefix);
        if self.path_style {
            format!("/{}/{key}", self.config.bucket)
        } else {
            format!("/{key}")
        }
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> io::Result<reqwest::Response> {
        let payload_hash = hex(&Sha256::digest(body.as_deref().unwrap_or_default()));
        let amz_date = amz_date(std::time::SystemTime::now());
        let auth = sign(&SignInput {
            method: method.as_str(),
            host: &self.host,
            path,
            query: "",
            headers: &[],
            payload_hash: &payload_hash,
            amz_date: &amz_date,
            region: &self.config.region,
            access_key: &self.config.access_key,
            secret_key: &self.config.secret_key,
        });
        let mut req = self
            .http
            .request(method, format!("{}{}", self.base, uri_encode(path, false)))
            .header("x-amz-date", &amz_date)
            .header("x-amz-content-sha256", &payload_hash)
            .header("authorization", auth);
        if let Some(b) = body {
            req = req.body(b);
        }
        req.send().await.map_err(io::Error::other)
    }

    /// Creates the bucket when it is not there (tests, a fresh MinIO). In production the
    /// bucket is made beforehand, with its own retention and access rules.
    pub async fn ensure_bucket(&self) -> io::Result<()> {
        let path = if self.path_style {
            format!("/{}", self.config.bucket)
        } else {
            "/".to_owned()
        };
        let head = self.send(reqwest::Method::HEAD, &path, None).await?;
        if head.status().is_success() {
            return Ok(());
        }
        let put = self.send(reqwest::Method::PUT, &path, None).await?;
        let status = put.status();
        if status.is_success() || status == reqwest::StatusCode::CONFLICT {
            Ok(())
        } else {
            Err(s3_error("create bucket", put).await)
        }
    }
}

async fn s3_error(what: &str, r: reqwest::Response) -> io::Error {
    let status = r.status();
    let body = r.text().await.unwrap_or_default();
    // The S3 error document names the error; it carries no secret.
    let code = body
        .split_once("<Code>")
        .and_then(|(_, rest)| rest.split_once("</Code>"))
        .map_or("", |(c, _)| c);
    io::Error::other(format!("S3 {what}: HTTP {status} {code}"))
}

#[async_trait::async_trait]
impl Blobs for S3Blobs {
    async fn put(&self, key: &str, bytes: &[u8]) -> io::Result<()> {
        check_key(key)?;
        let r = self
            .send(
                reqwest::Method::PUT,
                &self.object_path(key),
                Some(bytes.to_vec()),
            )
            .await?;
        if r.status().is_success() {
            Ok(())
        } else {
            Err(s3_error("put", r).await)
        }
    }

    async fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        check_key(key)?;
        let r = self
            .send(reqwest::Method::GET, &self.object_path(key), None)
            .await?;
        match r.status() {
            s if s.is_success() => Ok(Some(r.bytes().await.map_err(io::Error::other)?.to_vec())),
            reqwest::StatusCode::NOT_FOUND => Ok(None),
            _ => Err(s3_error("get", r).await),
        }
    }

    async fn delete(&self, key: &str) -> io::Result<()> {
        check_key(key)?;
        let r = self
            .send(reqwest::Method::DELETE, &self.object_path(key), None)
            .await?;
        if r.status().is_success() || r.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(s3_error("delete", r).await)
        }
    }

    async fn exists(&self, key: &str) -> io::Result<bool> {
        check_key(key)?;
        let r = self
            .send(reqwest::Method::HEAD, &self.object_path(key), None)
            .await?;
        match r.status() {
            s if s.is_success() => Ok(true),
            reqwest::StatusCode::NOT_FOUND => Ok(false),
            s => Err(io::Error::other(format!("S3 head: HTTP {s}"))),
        }
    }
}

// ---- Signature Version 4 ---------------------------------------------------------------

struct SignInput<'a> {
    method: &'a str,
    host: &'a str,
    /// Not yet URI-encoded.
    path: &'a str,
    /// Already canonical (sorted, encoded), or empty.
    query: &'a str,
    /// Extra signed headers, lowercase names.
    headers: &'a [(&'a str, &'a str)],
    payload_hash: &'a str,
    /// `YYYYMMDDTHHMMSSZ`.
    amz_date: &'a str,
    region: &'a str,
    access_key: &'a str,
    secret_key: &'a str,
}

/// The `Authorization` header of a request.
fn sign(i: &SignInput<'_>) -> String {
    let mut headers: Vec<(String, String)> = vec![
        ("host".into(), i.host.into()),
        ("x-amz-content-sha256".into(), i.payload_hash.into()),
        ("x-amz-date".into(), i.amz_date.into()),
    ];
    headers.extend(
        i.headers
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned())),
    );
    headers.sort();
    let canonical_headers: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed_headers = headers
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical = format!(
        "{}\n{}\n{}\n{canonical_headers}\n{signed_headers}\n{}",
        i.method,
        uri_encode(i.path, false),
        i.query,
        i.payload_hash
    );
    let date = &i.amz_date[..8.min(i.amz_date.len())];
    let scope = format!("{date}/{}/s3/aws4_request", i.region);
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{scope}\n{}",
        i.amz_date,
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let mut key = hmac(format!("AWS4{}", i.secret_key).as_bytes(), date.as_bytes());
    for part in [i.region, "s3", "aws4_request"] {
        key = hmac(&key, part.as_bytes());
    }
    let signature = hex(&hmac(&key, to_sign.as_bytes()));
    format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        i.access_key
    )
}

/// HMAC-SHA256 (RFC 2104).
fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(data);
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Percent-encodes all but the unreserved characters (and `/`, unless `slash`).
fn uri_encode(s: &str, slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(b));
            }
            b'/' if !slash => out.push('/'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `YYYYMMDDTHHMMSSZ` in UTC.
fn amz_date(t: std::time::SystemTime) -> String {
    let secs = t
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Days since 1970-01-01 to a civil date (H. Hinnant's algorithm).
    let z = i64::try_from(days).unwrap_or(0) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// The "GET Object" example of the AWS Signature Version 4 documentation for S3.
    #[test]
    fn signature_matches_the_aws_example() {
        let empty = hex(&Sha256::digest(b""));
        assert_eq!(
            empty,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let auth = sign(&SignInput {
            method: "GET",
            host: "examplebucket.s3.amazonaws.com",
            path: "/test.txt",
            query: "",
            headers: &[("range", "bytes=0-9")],
            payload_hash: &empty,
            amz_date: "20130524T000000Z",
            region: "us-east-1",
            access_key: "AKIAIOSFODNN7EXAMPLE",
            secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        });
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, \
             SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, \
             Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    /// RFC 4231, test case 2.
    #[test]
    fn hmac_sha256_matches_rfc_4231() {
        assert_eq!(
            hex(&hmac(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        let long_key = [0xaa_u8; 131];
        assert_eq!(
            hex(&hmac(
                &long_key,
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn dates_and_encoding() {
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_369_353_600);
        assert_eq!(amz_date(t), "20130524T000000Z");
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(951_782_400 + 3_661);
        assert_eq!(amz_date(t), "20000229T010101Z");
        assert_eq!(uri_encode("/a b/ü~", false), "/a%20b/%C3%BC~");
        assert_eq!(uri_encode("a/b", true), "a%2Fb");
    }

    #[test]
    fn keys_cannot_leave_the_root() {
        for bad in [
            "",
            "../x",
            "/etc/passwd",
            "a/../../b",
            "a\\b",
            "./a",
            "a//b",
        ] {
            assert!(check_key(bad).is_err(), "{bad:?}");
        }
        check_key("ab/abcdef").unwrap();
    }

    #[test]
    fn the_secret_is_not_in_debug() {
        let c = S3Config {
            endpoint: Some("http://127.0.0.1:9000".into()),
            region: "us-east-1".into(),
            bucket: "b".into(),
            prefix: String::new(),
            access_key: "AK".into(),
            secret_key: "very-secret".into(),
        };
        let s = S3Blobs::new(c.clone()).unwrap();
        assert!(!format!("{c:?}{s:?}").contains("very-secret"));
        assert_eq!(s.object_path("ab/cd"), "/b/ab/cd");
        assert_eq!(s.host, "127.0.0.1:9000");
    }

    #[tokio::test]
    async fn local_blobs_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let b = LocalBlobs::new(dir.path().join("a")).unwrap();
        assert!(!b.exists("ab/abc").await.unwrap());
        assert_eq!(b.get("ab/abc").await.unwrap(), None);
        b.put("ab/abc", b"hello").await.unwrap();
        b.put("ab/abc", b"hello").await.unwrap();
        assert!(b.exists("ab/abc").await.unwrap());
        assert_eq!(b.get("ab/abc").await.unwrap().unwrap(), b"hello");
        b.delete("ab/abc").await.unwrap();
        b.delete("ab/abc").await.unwrap();
        assert!(!b.exists("ab/abc").await.unwrap());
        assert!(b.put("../escape", b"x").await.is_err());
        assert_eq!(
            std::fs::read_dir(dir.path().join("a/ab")).unwrap().count(),
            0
        );
    }
}
