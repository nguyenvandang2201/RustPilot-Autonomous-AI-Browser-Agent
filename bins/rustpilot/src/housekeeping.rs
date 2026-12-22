//! `rustpilot memory` and `rustpilot gc`: site hints and screenshot retention.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Context as _;
use clap::{Args, Subcommand};
use rp_memory::HintStore;

#[derive(Debug, Subcommand)]
pub enum MemoryCommand {
    /// List the site hints per domain.
    List(MemoryFile),
    /// Delete every hint of a domain.
    Forget {
        /// The domain, as listed (`shop.example.vn`).
        domain: String,
        #[command(flatten)]
        file: MemoryFile,
    },
    /// Delete expired hints.
    Purge(MemoryFile),
}

#[derive(Debug, Args)]
pub struct MemoryFile {
    /// Site hints file.
    #[arg(long, default_value = "memory/site-hints.json")]
    pub memory_file: PathBuf,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

pub fn memory(cmd: &MemoryCommand) -> anyhow::Result<bool> {
    let open = |f: &MemoryFile| {
        HintStore::open(&f.memory_file)
            .with_context(|| format!("site hints file {}", f.memory_file.display()))
    };
    match cmd {
        MemoryCommand::List(f) => {
            let store = open(f)?;
            let all = store.list();
            if all.is_empty() {
                println!("Chưa có gợi ý nào ({}).", f.memory_file.display());
            }
            let now = now_ms();
            for (domain, hints) in all {
                println!("{domain}");
                for h in hints {
                    let days = h.expires_ms.saturating_sub(now) / 86_400_000;
                    println!(
                        "  {:>3.0}%  còn {days:>2} ngày  {}",
                        h.confidence * 100.0,
                        h.text
                    );
                }
            }
        }
        MemoryCommand::Forget { domain, file } => {
            let n = open(file)?.forget_domain(domain)?;
            println!("Đã xoá {n} gợi ý của {domain}.");
        }
        MemoryCommand::Purge(f) => {
            let n = open(f)?.purge_expired(now_ms())?;
            println!("Đã xoá {n} gợi ý hết hạn.");
        }
    }
    Ok(true)
}

#[derive(Debug, Args)]
pub struct GcArgs {
    /// Where run traces are.
    #[arg(long, default_value = "runs")]
    pub runs_dir: PathBuf,
    /// Keep screenshots for this many days.
    #[arg(long, default_value_t = 30)]
    pub keep_days: u64,
    /// Delete the screenshots of this task id now, whatever their age.
    #[arg(long)]
    pub task: Option<String>,
}

/// Deletes `screenshots/*.jpg` in trace folders: those of `task`, or those older than `keep`.
pub fn delete_screenshots(runs: &Path, keep: Duration, task: Option<&str>) -> std::io::Result<u64> {
    let mut deleted = 0;
    let Ok(entries) = std::fs::read_dir(runs) else {
        return Ok(0);
    };
    let cutoff = SystemTime::now().checked_sub(keep);
    for run in entries.flatten() {
        let name = run.file_name().to_string_lossy().into_owned();
        if task.is_some_and(|t| t != name) {
            continue;
        }
        let dir = run.path().join("screenshots");
        let Ok(shots) = std::fs::read_dir(&dir) else {
            continue;
        };
        for shot in shots.flatten() {
            let path = shot.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jpg") {
                continue;
            }
            let old = match (cutoff, shot.metadata().and_then(|m| m.modified())) {
                (Some(c), Ok(t)) => t < c,
                _ => false,
            };
            if task.is_some() || old {
                std::fs::remove_file(&path)?;
                deleted += 1;
            }
        }
    }
    Ok(deleted)
}

pub fn gc(args: &GcArgs) -> anyhow::Result<bool> {
    let keep = Duration::from_secs(args.keep_days * 86_400);
    let n = delete_screenshots(&args.runs_dir, keep, args.task.as_deref())
        .with_context(|| format!("cleaning {}", args.runs_dir.display()))?;
    println!("Đã xoá {n} ảnh chụp màn hình.");
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshots_are_deleted_per_task_or_by_age() {
        let dir = tempfile::tempdir().unwrap();
        for task in ["t1", "t2"] {
            let shots = dir.path().join(task).join("screenshots");
            std::fs::create_dir_all(&shots).unwrap();
            std::fs::write(shots.join("step_001.jpg"), b"x").unwrap();
            std::fs::write(shots.join("notes.txt"), b"x").unwrap();
        }
        // Nothing is older than a day yet.
        assert_eq!(
            delete_screenshots(dir.path(), Duration::from_secs(86_400), None).unwrap(),
            0
        );
        assert_eq!(
            delete_screenshots(dir.path(), Duration::from_secs(86_400), Some("t1")).unwrap(),
            1
        );
        assert!(!dir.path().join("t1/screenshots/step_001.jpg").exists());
        assert!(dir.path().join("t1/screenshots/notes.txt").exists());
        // A retention of zero deletes everything left.
        assert_eq!(
            delete_screenshots(dir.path(), Duration::ZERO, None).unwrap(),
            1
        );
        assert_eq!(
            delete_screenshots(&dir.path().join("missing"), Duration::ZERO, None).unwrap(),
            0
        );
    }
}
