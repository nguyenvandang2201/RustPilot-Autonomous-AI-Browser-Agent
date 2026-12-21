//! `find`: match a natural-language query against element roles and names.
//!
//! Phase 1 uses word matching (accent-insensitive). Phase 3 adds an LLM-backed `find`.

use crate::normalize::words;
use crate::refs::RefRegistry;
use crate::serialize::element_line;
use crate::tree::PageTree;

const MAX_RESULTS: usize = 20;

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
