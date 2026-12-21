//! `rustpilot doctor`: environment checks.
//!
//! Required checks (a failure makes the command exit with status 1):
//! a Chrome/Chromium executable and a writable runs folder.
//! Advisory checks (warnings only): LLM credentials and, with `--online`,
//! reachability of the Claude API host.

use std::env;
use std::fs;
use std::io::Write as _;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::Args;

/// Arguments of `rustpilot doctor`.
#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Also check that the Claude API host is reachable over the network.
    #[arg(long)]
    online: bool,

    /// Folder where task traces are written.
    #[arg(long, default_value = "runs")]
    runs_dir: PathBuf,
}

/// Outcome of one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

/// One line of the doctor report.
#[derive(Debug, Clone)]
pub struct Check {
    pub name: &'static str,
    pub status: Status,
    pub detail: String,
}

impl Check {
    fn new(name: &'static str, status: Status, detail: impl Into<String>) -> Self {
        Self {
            name,
            status,
            detail: detail.into(),
        }
    }
}

/// Runs every check, prints the report and returns the process exit code.
pub fn run(args: &DoctorArgs) -> ExitCode {
    let mut checks = vec![
        check_browser(&|key| env::var_os(key), &|p| p.is_file()),
        check_runs_dir(&args.runs_dir),
        check_credentials(&|key| env::var_os(key), home_dir().as_deref()),
    ];
    if args.online {
        checks.push(check_api_reachable(
            "api.anthropic.com",
            443,
            Duration::from_secs(5),
        ));
    }

    let report = render(&checks);
    // Printing the report is the purpose of the command.
    let mut out = std::io::stdout().lock();
    if out.write_all(report.as_bytes()).is_err() {
        return ExitCode::FAILURE;
    }

    if checks.iter().any(|c| c.status == Status::Fail) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Formats the checks as a plain-text report.
pub fn render(checks: &[Check]) -> String {
    let mut s = String::from("RustPilot doctor\n");
    for c in checks {
        let tag = match c.status {
            Status::Ok => "[ OK ]",
            Status::Warn => "[WARN]",
            Status::Fail => "[FAIL]",
        };
        s.push_str(&format!("{tag} {:<12} {}\n", c.name, c.detail));
    }
    let fails = checks.iter().filter(|c| c.status == Status::Fail).count();
    let warns = checks.iter().filter(|c| c.status == Status::Warn).count();
    s.push_str(&format!("\n{fails} failed, {warns} warning(s)\n"));
    s
}

/// Well-known Chrome/Chromium locations, most specific first.
fn browser_candidates() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        for base in ["C:\\Program Files", "C:\\Program Files (x86)"] {
            v.push(PathBuf::from(base).join("Google\\Chrome\\Application\\chrome.exe"));
        }
        if let Some(local) = env::var_os("LOCALAPPDATA") {
            v.push(PathBuf::from(local).join("Google\\Chrome\\Application\\chrome.exe"));
        }
    } else if cfg!(target_os = "macos") {
        v.push(PathBuf::from(
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        ));
        v.push(PathBuf::from(
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ));
    } else {
        for p in [
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/opt/google/chrome/chrome",
        ] {
            v.push(PathBuf::from(p));
        }
    }
    v
}

/// Finds a browser: `RP_CHROME_PATH` wins, then well-known install locations.
pub fn check_browser(
    var: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    exists: &dyn Fn(&Path) -> bool,
) -> Check {
    if let Some(p) = var("RP_CHROME_PATH") {
        let path = PathBuf::from(p);
        return if exists(&path) {
            Check::new(
                "browser",
                Status::Ok,
                format!("{} (from RP_CHROME_PATH)", path.display()),
            )
        } else {
            Check::new(
                "browser",
                Status::Fail,
                format!(
                    "RP_CHROME_PATH points to {}, which is not a file",
                    path.display()
                ),
            )
        };
    }
    match browser_candidates().into_iter().find(|p| exists(p)) {
        Some(p) => Check::new("browser", Status::Ok, p.display().to_string()),
        None => Check::new(
            "browser",
            Status::Fail,
            "no Chrome/Chromium found; install Chrome for Testing or set RP_CHROME_PATH",
        ),
    }
}

/// Verifies that the runs folder exists (creating it if needed) and is writable.
pub fn check_runs_dir(dir: &Path) -> Check {
    if let Err(e) = fs::create_dir_all(dir) {
        return Check::new(
            "runs dir",
            Status::Fail,
            format!("cannot create {}: {e}", dir.display()),
        );
    }
    let probe = dir.join(".rustpilot-doctor-probe");
    let result = fs::write(&probe, b"ok").and_then(|()| fs::remove_file(&probe));
    match result {
        Ok(()) => Check::new(
            "runs dir",
            Status::Ok,
            format!("{} is writable", dir.display()),
        ),
        Err(e) => Check::new(
            "runs dir",
            Status::Fail,
            format!("{} is not writable: {e}", dir.display()),
        ),
    }
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Reports whether Claude API credentials are configured. Never prints secret values.
pub fn check_credentials(
    var: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    home: Option<&Path>,
) -> Check {
    for key in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"] {
        if var(key).is_some_and(|v| !v.is_empty()) {
            return Check::new("credentials", Status::Ok, format!("{key} is set"));
        }
    }
    if let Some(profile_dir) = home.map(|h| h.join(".config").join("anthropic"))
        && profile_dir.is_dir()
    {
        return Check::new(
            "credentials",
            Status::Ok,
            format!(
                "credential profile folder found at {}",
                profile_dir.display()
            ),
        );
    }
    Check::new(
        "credentials",
        Status::Warn,
        "no Claude credentials found; run `ant auth login` or set ANTHROPIC_API_KEY \
         (only needed for live LLM runs; tests use mocks)",
    )
}

/// Tries a TCP connection to the API host.
pub fn check_api_reachable(host: &str, port: u16, timeout: Duration) -> Check {
    let addrs = match (host, port).to_socket_addrs() {
        Ok(a) => a.collect::<Vec<_>>(),
        Err(e) => {
            return Check::new(
                "network",
                Status::Warn,
                format!("cannot resolve {host}: {e}"),
            );
        }
    };
    for addr in &addrs {
        if TcpStream::connect_timeout(addr, timeout).is_ok() {
            return Check::new("network", Status::Ok, format!("{host}:{port} reachable"));
        }
    }
    Check::new(
        "network",
        Status::Warn,
        format!("{host}:{port} not reachable"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn no_env(_: &str) -> Option<OsString> {
        None
    }

    #[test]
    fn browser_from_env_var_wins() {
        let var = |k: &str| (k == "RP_CHROME_PATH").then(|| OsString::from("/opt/chrome"));
        let c = check_browser(&var, &|p| p == Path::new("/opt/chrome"));
        assert_eq!(c.status, Status::Ok);
        assert!(c.detail.contains("RP_CHROME_PATH"));
    }

    #[test]
    fn browser_env_var_pointing_nowhere_fails() {
        let var = |k: &str| (k == "RP_CHROME_PATH").then(|| OsString::from("/missing"));
        let c = check_browser(&var, &|_| false);
        assert_eq!(c.status, Status::Fail);
    }

    #[test]
    fn missing_browser_fails() {
        let c = check_browser(&no_env, &|_| false);
        assert_eq!(c.status, Status::Fail);
    }

    #[test]
    fn credentials_never_print_the_value() {
        let var = |k: &str| (k == "ANTHROPIC_API_KEY").then(|| OsString::from("sk-secret-value"));
        let c = check_credentials(&var, None);
        assert_eq!(c.status, Status::Ok);
        assert!(!c.detail.contains("sk-secret-value"));
    }

    #[test]
    fn empty_api_key_is_not_credentials() {
        let var = |k: &str| (k == "ANTHROPIC_API_KEY").then(OsString::new);
        let c = check_credentials(&var, Some(Path::new("/nonexistent-home")));
        assert_eq!(c.status, Status::Warn);
    }

    #[test]
    fn runs_dir_is_created_and_writable() {
        let dir = env::temp_dir().join(format!("rp-doctor-test-{}", std::process::id()));
        let c = check_runs_dir(&dir);
        assert_eq!(c.status, Status::Ok);
        assert!(dir.is_dir());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn report_counts_failures_and_warnings() {
        let checks = vec![
            Check::new("a", Status::Ok, "fine"),
            Check::new("b", Status::Warn, "hmm"),
            Check::new("c", Status::Fail, "bad"),
        ];
        let r = render(&checks);
        assert!(r.contains("[FAIL] c"));
        assert!(r.contains("1 failed, 1 warning(s)"));
    }
}
