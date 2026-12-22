//! `find`: match a natural-language query against element roles and names.
//!
//! [`find`] matches words (accent-insensitive). [`candidates`] and [`format_picked`] support
//! the LLM-backed `find`: a model picks from the candidate list, word matching is the fallback.

use crate::normalize::words;
use crate::refs::RefRegistry;
use crate::serialize::element_line;
use crate::tree::PageTree;

/// The most elements `find` returns.
pub const MAX_RESULTS: usize = 20;

/// Words in a query that name a role rather than content.
fn role_words(role: &str) -> &'static [&'static str] {
    match role {
        "button" => &["button", "nut", "btn"],
        "link" => &["link", "lien", "ket"],
        "textbox" | "searchbox" | "combobox" => &[
            "field", "input", "box", "textbox", "o", "nhap", "search", "tim",
        ],
        "checkbox" => &["checkbox", "check", "tick"],
        "radio" => &["radio", "option"],
        "option" => &["option"],
        "tab" => &["tab"],
        "menuitem" => &["menu", "item"],
        "heading" => &["heading", "title", "tieu", "de"],
        "dialog" | "alertdialog" => &["dialog", "popup", "modal"],
        "table" => &["table", "bang"],
        _ => &[],
    }
}

/// Returns up to 20 matching elements in the `read_page` format, best first.
/// The nearest shown ancestor of element `i` that has a reference.
fn container(tree: &PageTree, i: usize) -> Option<usize> {
    let depth = tree.elements[i].depth;
    tree.elements[..i]
        .iter()
        .rposition(|e| e.depth < depth && !e.is_text && e.backend_node_id.is_some())
}

pub fn find(tree: &PageTree, refs: &mut RefRegistry, query: &str) -> String {
    let query_words = words(query);
    if query_words.is_empty() {
        return "Error: the query is empty.".to_owned();
    }
    let mut scored: Vec<(f64, usize)> = Vec::new();
    for (i, e) in tree.elements.iter().enumerate() {
        if !e.rendered || (!e.is_text && e.backend_node_id.is_none()) {
            continue;
        }
        let mut name_words = words(&e.name);
        if let Some(v) = &e.value {
            name_words.extend(words(v));
        }
        let roles = role_words(&e.info.role);
        let mut score = 0.0;
        let mut content_hit = false;
        for q in &query_words {
            if name_words.iter().any(|w| w == q) {
                score += 1.0;
                content_hit = true;
            } else if q.chars().count() >= 3 && name_words.iter().any(|w| w.starts_with(q.as_str()))
            {
                score += 0.6;
                content_hit = true;
            } else if roles.contains(&q.as_str()) {
                score += 0.5;
            }
        }
        if score == 0.0 || (!content_hit && name_words.is_empty() && !e.interactive) {
            continue;
        }
        score /= query_words.len() as f64;
        if e.interactive {
            score += 0.2;
        }
        if e.in_viewport {
            score += 0.1;
        }
        scored.push((score, i));
    }
    if scored.is_empty() {
        return format!("No elements match \"{query}\". Try read_page with filter \"all\".");
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, i)| match container(tree, i) {
            // Text has no reference: name the element around it, to click or read.
            Some(c) if tree.elements[i].is_text => {
                format!(
                    "{} in {}",
                    element_line(&tree.elements[i], refs),
                    element_line(&tree.elements[c], refs)
                )
            }
            _ => element_line(&tree.elements[i], refs),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The elements a model picks from for `find`: one line per element that has a reference,
/// in document order. Interactive elements and headings come first when the list must be cut.
pub fn candidates(tree: &PageTree, refs: &mut RefRegistry, max_chars: usize) -> String {
    let wanted = |e: &crate::tree::Element| {
        e.rendered
            && !e.is_text
            && e.backend_node_id.is_some()
            && (e.interactive || !e.name.is_empty())
    };
    let primary = |e: &crate::tree::Element| e.interactive || e.role == "heading";
    let mut keep = vec![false; tree.elements.len()];
    let mut used = 0;
    for pass in [true, false] {
        for (i, e) in tree.elements.iter().enumerate() {
            if keep[i] || !wanted(e) || primary(e) != pass {
                continue;
            }
            // Estimated line length, without assigning a reference yet.
            let cost = e.role.len() + e.name.chars().count().min(120) + 24;
            if used + cost > max_chars {
                continue;
            }
            used += cost;
            keep[i] = true;
        }
    }
    tree.elements
        .iter()
        .zip(keep)
        .filter(|(_, k)| *k)
        .map(|(e, _)| {
            let mut line = element_line(e, refs);
            if !e.in_viewport {
                line.push_str(" (off screen)");
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `find` result for the references a model picked, in its order. References that are
/// not on the page are dropped; `None` when none is left.
pub fn format_picked(tree: &PageTree, refs: &mut RefRegistry, picked: &[String]) -> Option<String> {
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<i64> = picked
        .iter()
        .filter_map(|r| refs.resolve(r))
        .filter(|id| seen.insert(*id))
        .collect();
    let lines: Vec<String> = ids
        .into_iter()
        .filter_map(|id| tree.elements.iter().find(|e| e.backend_node_id == Some(id)))
        .take(MAX_RESULTS)
        .map(|e| element_line(e, refs))
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}
