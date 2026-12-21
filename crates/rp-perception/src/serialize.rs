//! The `read_page` text format.

use std::fmt::Write as _;

use rp_core::ReadFilter;

use crate::normalize::clip;
use crate::refs::RefRegistry;
use crate::tree::{Element, PageTree};

/// The toolset caps `read_page` output at 50,000 characters.
pub const MAX_OUTPUT_CHARS: usize = 50_000;
const DEFAULT_DEPTH: u32 = 15;
const NAME_CHARS: usize = 150;
const TEXT_CHARS: usize = 300;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReadOptions {
    pub filter: Option<ReadFilter>,
    pub depth: Option<u32>,
    /// Only the subtree of this reference.
    pub reference: Option<String>,
    /// Character cap; defaults to [`MAX_OUTPUT_CHARS`].
    pub max_chars: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    StaleRef(String),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StaleRef(r) => write!(
                f,
                "Error: {r} is stale or not found on the current page. Re-read the page to get fresh references."
            ),
        }
    }
}

impl std::error::Error for ReadError {}

fn included(e: &Element, filter: Option<ReadFilter>) -> bool {
    match filter {
        None => e.rendered && e.in_viewport,
        Some(ReadFilter::Interactive) => e.interactive && e.rendered && e.in_viewport,
        Some(ReadFilter::All) => e.rendered,
    }
}

/// Formats one element line (without indentation or newline).
pub fn element_line(e: &Element, refs: &mut RefRegistry) -> String {
    if e.is_text {
        return format!("text \"{}\"", escape(&clip(&e.name, TEXT_CHARS)));
    }
    let mut line = if e.name.is_empty() && !e.interactive {
        e.role.clone()
    } else {
        format!("{} \"{}\"", e.role, escape(&clip(&e.name, NAME_CHARS)))
    };
    if let Some(id) = e.backend_node_id {
        let _ = write!(line, " [{}]", refs.ref_for(id));
    }
    if let Some(v) = &e.value {
        let shown = if e.info.input_type.as_deref() == Some("password") {
            if v.is_empty() {
                String::new()
            } else {
                "••••".to_owned()
            }
        } else {
            clip(v, NAME_CHARS)
        };
        let _ = write!(line, " value=\"{}\"", escape(&shown));
    }
    for s in &e.states {
        line.push(' ');
        line.push_str(s);
    }
    line
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Serializes the page in the `read_page` format, assigning references as it goes.
pub fn read_page(
    tree: &PageTree,
    refs: &mut RefRegistry,
    opts: &ReadOptions,
) -> Result<String, ReadError> {
    let max_chars = opts.max_chars.unwrap_or(MAX_OUTPUT_CHARS);
    let depth_limit = opts.depth.unwrap_or(DEFAULT_DEPTH).max(1);

    let range = match &opts.reference {
        None => 0..tree.elements.len(),
        Some(r) => {
            let node = refs
                .resolve(r)
                .ok_or_else(|| ReadError::StaleRef(r.clone()))?;
            let start = tree
                .elements
                .iter()
                .position(|e| e.backend_node_id == Some(node))
                .ok_or_else(|| ReadError::StaleRef(r.clone()))?;
            let base = tree.elements[start].depth;
            let end = tree.elements[start + 1..]
                .iter()
                .position(|e| e.depth <= base)
                .map_or(tree.elements.len(), |p| start + 1 + p);
            start..end
        }
    };
    // A scoped read shows the subtree whatever its position.
    let filter = if opts.reference.is_some() && opts.filter.is_none() {
        Some(ReadFilter::All)
    } else {
        opts.filter
    };
    let flat = filter == Some(ReadFilter::Interactive);

    let mut out = String::new();
    let mut truncated = false;
    // Depths of the included ancestors of the current element.
    let mut shown_depths: Vec<u32> = Vec::new();
    let base_depth = tree.elements.get(range.start).map_or(0, |e| e.depth);
    let mut lines = 0usize;
    for e in &tree.elements[range.clone()] {
        let rel = e.depth.saturating_sub(base_depth);
        while shown_depths.last().is_some_and(|d| *d >= rel) {
            shown_depths.pop();
        }
        if !included(e, filter) || rel >= depth_limit {
            continue;
        }
        let indent = if flat { 0 } else { shown_depths.len() };
        let line = format!("{}{}\n", "  ".repeat(indent), element_line(e, refs));
        if out.len() + line.len() > max_chars {
            truncated = true;
            break;
        }
        out.push_str(&line);
        lines += 1;
        shown_depths.push(rel);
    }

    if truncated {
        let _ = writeln!(
            out,
            "[Output truncated at {max_chars} characters. Use a smaller depth or pass the ref of a section to read it.]"
        );
    } else if lines == 0 {
        out.push_str(match filter {
            Some(ReadFilter::Interactive) => {
                "No interactive elements are visible in the viewport.\n"
            }
            _ => "No visible elements.\n",
        });
    }
    if filter != Some(ReadFilter::All) && opts.reference.is_none() {
        let below = tree
            .elements
            .iter()
            .filter(|e| e.interactive && e.rendered && !e.in_viewport)
            .count();
        if below > 0 && !truncated {
            let _ = writeln!(
                out,
                "({below} more interactive elements are outside the viewport: scroll, or use read_page with filter \"all\".)"
            );
        }
    }
    Ok(out)
}
