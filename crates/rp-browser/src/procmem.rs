//! Memory of a process tree, read from `/proc` (Linux).

/// The summed proportional set size, in kB, of `root` and every process under it.
#[cfg(target_os = "linux")]
#[must_use]
pub fn tree_pss_kb(root: u32) -> Option<u64> {
    use std::collections::HashMap;

    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        // The name is in parentheses and may contain spaces: fields follow the last ')'.
        let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r) else {
            continue;
        };
        if let Some(ppid) = rest
            .split_whitespace()
            .nth(1)
            .and_then(|p| p.parse::<u32>().ok())
        {
            children.entry(ppid).or_default().push(pid);
        }
    }
    let mut total = 0;
    let mut stack = vec![root];
    let mut seen = 0;
    while let Some(pid) = stack.pop() {
        seen += 1;
        total += pss_kb(pid).unwrap_or(0);
        if let Some(c) = children.get(&pid) {
            stack.extend(c);
        }
    }
    (seen > 0 && total > 0).then_some(total)
}

#[cfg(target_os = "linux")]
fn pss_kb(pid: u32) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
        .or_else(|_| std::fs::read_to_string(format!("/proc/{pid}/status")))
        .ok()?;
    let key = if text.contains("\nPss:") || text.starts_with("Pss:") {
        "Pss:"
    } else {
        "VmRSS:"
    };
    text.lines()
        .find(|l| l.starts_with(key))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse().ok())
}

#[cfg(not(target_os = "linux"))]
#[must_use]
pub fn tree_pss_kb(_root: u32) -> Option<u64> {
    None
}

/// The proportional set size of one process (not its children), in MB. `None` off Linux.
#[must_use]
pub fn process_memory_mb(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        pss_kb(pid).map(|kb| kb / 1024)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn this_process_has_some_memory() {
        let kb = super::tree_pss_kb(std::process::id()).unwrap();
        assert!(kb > 100, "{kb} kB");
    }
}
