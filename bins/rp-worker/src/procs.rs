//! The worker's processes, itself and the browsers it started (with their own children),
//! read from `/proc` on Linux: how much memory they hold, and whether processes are left
//! behind after their tasks end.

/// The worker and every process below it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tree {
    /// Resident memory of the worker process itself.
    pub own_rss: u64,
    /// Resident memory of the processes below it (Chrome), counted once each; pages they
    /// share are counted in each of them.
    pub children_rss: u64,
    /// Processes below the worker.
    pub children: u64,
}

#[cfg(target_os = "linux")]
pub fn tree() -> Option<Tree> {
    use std::collections::HashMap;

    /// PPid and VmRSS (bytes) from `/proc/<pid>/status`; a process that has just ended, or a
    /// zombie, has no VmRSS.
    fn status(pid: u32) -> Option<(u32, u64)> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let mut ppid = None;
        let mut rss = 0;
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("PPid:") {
                ppid = v.trim().parse().ok();
            } else if let Some(v) = line.strip_prefix("VmRSS:") {
                rss = v
                    .trim()
                    .trim_end_matches("kB")
                    .trim()
                    .parse::<u64>()
                    .unwrap_or(0)
                    * 1024;
            }
        }
        Some((ppid?, rss))
    }

    let me = std::process::id();
    let mut children: HashMap<u32, Vec<(u32, u64)>> = HashMap::new();
    let mut own_rss = 0;
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let Some((ppid, rss)) = status(pid) else {
            continue;
        };
        if pid == me {
            own_rss = rss;
        } else {
            children.entry(ppid).or_default().push((pid, rss));
        }
    }
    let mut tree = Tree {
        own_rss,
        children_rss: 0,
        children: 0,
    };
    let mut next = vec![me];
    while let Some(pid) = next.pop() {
        for (child, rss) in children.remove(&pid).unwrap_or_default() {
            tree.children += 1;
            tree.children_rss += rss;
            next.push(child);
        }
    }
    Some(tree)
}

#[cfg(not(target_os = "linux"))]
pub fn tree() -> Option<Tree> {
    None
}

/// The tree in Prometheus' text format; nothing where `/proc` is not there.
pub fn render(tree: Option<Tree>) -> String {
    let Some(t) = tree else {
        return String::new();
    };
    format!(
        "# HELP rp_worker_memory_rss_bytes Resident memory: the worker, and the browsers below it.\n\
         # TYPE rp_worker_memory_rss_bytes gauge\n\
         rp_worker_memory_rss_bytes{{process=\"worker\"}} {}\n\
         rp_worker_memory_rss_bytes{{process=\"browsers\"}} {}\n\
         # HELP rp_worker_child_processes Processes below the worker (browsers and their children).\n\
         # TYPE rp_worker_child_processes gauge\nrp_worker_child_processes {}\n",
        t.own_rss, t.children_rss, t.children
    )
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn children_are_found_and_counted() {
        let before = tree().unwrap();
        assert!(before.own_rss > 0);
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let during = tree().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(during.children > before.children, "{before:?} {during:?}");
        assert!(
            during.children_rss > before.children_rss,
            "{before:?} {during:?}"
        );
        let text = render(Some(during));
        assert!(text.contains("rp_worker_child_processes "), "{text}");
    }
}
