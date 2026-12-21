//! Writes the spike results as JSON and as a Markdown table.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::checks::Capability;
use crate::measure::{MemoryRow, SiteRow, percentile};

#[derive(Debug, Serialize)]
pub struct Report {
    pub browser: String,
    pub capabilities: Vec<Capability>,
    /// CDP round trip p50 / p95 in ms.
    pub latency_ms: (f64, f64),
    pub sites: Vec<SiteRow>,
    pub memory: Option<MemoryRow>,
}

fn pct(values: impl Iterator<Item = f64>) -> (f64, f64) {
    let mut v: Vec<f64> = values.collect();
    v.sort_by(f64::total_cmp);
    (percentile(&v, 50.0), percentile(&v, 95.0))
}

/// Renders the report as Markdown.
pub fn markdown(r: &Report) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "# CDP spike report\n\nBrowser: `{}`\n", r.browser);
    let _ = writeln!(
        s,
        "## Capabilities\n\n| Check | Result | Detail |\n|---|---|---|"
    );
    for c in &r.capabilities {
        let _ = writeln!(
            s,
            "| {} | {} | {} |",
            c.name,
            if c.ok { "OK" } else { "FAIL" },
            c.detail.replace('|', "\\|")
        );
    }
    let _ = writeln!(
        s,
        "\nCDP round trip (`Browser.getVersion`, 50 calls): p50 {:.2} ms, p95 {:.2} ms\n",
        r.latency_ms.0, r.latency_ms.1
    );

    let ok: Vec<&SiteRow> = r.sites.iter().filter(|x| x.error.is_none()).collect();
    if !r.sites.is_empty() {
        let _ = writeln!(s, "## Sites ({} of {} measured)\n", ok.len(), r.sites.len());
        let _ = writeln!(
            s,
            "| Site | Load ms | AX ms | AX nodes | DOMSnapshot ms | DOM nodes | Screenshot ms | Interactive | ~Tokens |"
        );
        let _ = writeln!(s, "|---|---:|---:|---:|---:|---:|---:|---:|---:|");
        for x in &r.sites {
            match &x.error {
                None => {
                    let _ = writeln!(
                        s,
                        "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                        x.url,
                        x.load_ms,
                        x.ax_ms,
                        x.ax_nodes,
                        x.snapshot_ms,
                        x.dom_nodes,
                        x.screenshot_ms,
                        x.interactive,
                        x.est_tokens
                    );
                }
                Some(e) => {
                    let _ = writeln!(
                        s,
                        "| {} | failed: {} | | | | | | | |",
                        x.url,
                        e.replace('|', "\\|")
                    );
                }
            }
        }
        if !ok.is_empty() {
            let ax = pct(ok.iter().map(|x| x.ax_ms as f64));
            let snap = pct(ok.iter().map(|x| x.snapshot_ms as f64));
            let both = pct(ok.iter().map(|x| (x.ax_ms + x.snapshot_ms) as f64));
            let shot = pct(ok.iter().map(|x| x.screenshot_ms as f64));
            let tok = pct(ok.iter().map(|x| x.est_tokens as f64));
            let _ = writeln!(s, "\n| Metric | p50 | p95 |\n|---|---:|---:|");
            let _ = writeln!(s, "| AX tree capture (ms) | {:.0} | {:.0} |", ax.0, ax.1);
            let _ = writeln!(
                s,
                "| DOMSnapshot capture (ms) | {:.0} | {:.0} |",
                snap.0, snap.1
            );
            let _ = writeln!(
                s,
                "| AX + DOMSnapshot, sequential (ms) | {:.0} | {:.0} |",
                both.0, both.1
            );
            let _ = writeln!(
                s,
                "| JPEG screenshot (ms) | {:.0} | {:.0} |",
                shot.0, shot.1
            );
            let _ = writeln!(
                s,
                "| Estimated observation tokens | {:.0} | {:.0} |",
                tok.0, tok.1
            );
        }
    }
    if let Some(m) = &r.memory {
        let _ = writeln!(
            s,
            "\n## Memory\n\n{} contexts loaded: Chrome RSS {:.0} MB → {:.0} MB, about **{:.0} MB per context** (upper bound; RSS counts shared pages more than once).",
            m.contexts, m.baseline_mb, m.loaded_mb, m.per_context_mb
        );
    }
    s
}

/// Writes `report.json` and `report.md` into `out` and returns the Markdown path.
pub fn write(r: &Report, out: &Path) -> anyhow::Result<PathBuf> {
    std::fs::write(out.join("report.json"), serde_json::to_vec_pretty(r)?)?;
    let md = out.join("report.md");
    std::fs::write(&md, markdown(r))?;
    Ok(md)
}
