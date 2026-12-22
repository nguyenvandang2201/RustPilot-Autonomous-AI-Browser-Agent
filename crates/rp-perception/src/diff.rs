//! What changed on a page between two snapshots.
//!
//! After an action, a short list of elements that appeared or went away tells the model
//! whether the action worked (a dialog opened, an error message appeared) without reading
//! the whole page again.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::tree::PageTree;

/// Roles worth reporting besides the interactive ones.
const NOTABLE_ROLES: &[&str] = &[
    "alert",
    "alertdialog",
    "dialog",
    "heading",
    "status",
    "log",
    "table",
];

/// The parts of a page that matter for a diff.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PageDigest {
    pub url: String,
    pub title: String,
    /// `role "name"` of interactive and notable elements, in document order.
    items: Vec<String>,
    /// Hash of all rendered text and values.
    content: u64,
}

impl PageDigest {
    #[must_use]
    pub fn of(tree: &PageTree) -> Self {
        let mut items = Vec::new();
        let mut h = DefaultHasher::new();
        for e in tree.elements.iter().filter(|e| e.rendered) {
            e.name.hash(&mut h);
            e.value.hash(&mut h);
            e.states.hash(&mut h);
            if e.is_text {
                continue;
            }
            if e.interactive || NOTABLE_ROLES.contains(&e.role.as_str()) {
                let name: String = e.name.chars().take(80).collect();
                items.push(format!("{} \"{}\"", e.role, name.replace('"', "\\\"")));
            }
        }
        Self {
            url: tree.url.clone(),
            title: tree.title.clone(),
            items,
            content: h.finish(),
        }
    }

    /// A number that changes when anything visible on the page changes.
    #[must_use]
    pub fn fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.url.hash(&mut h);
        self.content.hash(&mut h);
        h.finish()
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PageDiff {
    pub url_changed: bool,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// Text or values changed somewhere.
    pub content_changed: bool,
}

/// The multiset difference of the two item lists, in document order.
fn minus(a: &[String], b: &[String]) -> Vec<String> {
    let mut left: HashMap<&str, usize> = HashMap::new();
    for x in b {
        *left.entry(x.as_str()).or_default() += 1;
    }
    a.iter()
        .filter(|x| match left.get_mut(x.as_str()) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .cloned()
        .collect()
}

#[must_use]
pub fn diff(before: &PageDigest, after: &PageDigest) -> PageDiff {
    PageDiff {
        url_changed: before.url != after.url,
        added: minus(&after.items, &before.items),
        removed: minus(&before.items, &after.items),
        content_changed: before.content != after.content,
    }
}

impl PageDiff {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.url_changed
            && self.added.is_empty()
            && self.removed.is_empty()
            && !self.content_changed
    }

    /// A short report, at most `max_items` elements per list. `None` when nothing changed.
    #[must_use]
    pub fn render(&self, max_items: usize) -> Option<String> {
        if self.url_changed {
            // The model reads the new page anyway; a list of everything would only cost tokens.
            return None;
        }
        if self.is_empty() {
            return Some("Page changes: none visible.".to_owned());
        }
        let mut out = vec!["Page changes:".to_owned()];
        let list = |sign: &str, items: &[String], out: &mut Vec<String>| {
            for i in items.iter().take(max_items) {
                out.push(format!("{sign} {i}"));
            }
            if items.len() > max_items {
                out.push(format!("{sign} … and {} more", items.len() - max_items));
            }
        };
        list("+", &self.added, &mut out);
        list("-", &self.removed, &mut out);
        if self.added.is_empty() && self.removed.is_empty() {
            out.push("~ text or values changed".to_owned());
        }
        Some(out.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use rp_core::ElementInfo;

    use super::*;
    use crate::tree::Element;

    fn el(role: &str, name: &str, interactive: bool) -> Element {
        Element {
            backend_node_id: Some(1),
            role: role.into(),
            name: name.into(),
            value: None,
            states: vec![],
            depth: 0,
            is_text: role == "StaticText",
            interactive,
            rendered: true,
            in_viewport: true,
            rect: None,
            info: ElementInfo::default(),
        }
    }

    fn tree(url: &str, els: Vec<Element>) -> PageTree {
        PageTree {
            url: url.into(),
            title: String::new(),
            viewport: Default::default(),
            elements: els,
        }
    }

    #[test]
    fn reports_what_appeared_and_went_away() {
        let a = PageDigest::of(&tree(
            "http://x/",
            vec![
                el("button", "Đặt hàng", true),
                el("StaticText", "Giỏ hàng", false),
            ],
        ));
        let b = PageDigest::of(&tree(
            "http://x/",
            vec![
                el("dialog", "Xác nhận", false),
                el("button", "Đồng ý", true),
                el("StaticText", "Giỏ hàng", false),
            ],
        ));
        let d = diff(&a, &b);
        assert_eq!(d.added, ["dialog \"Xác nhận\"", "button \"Đồng ý\""]);
        assert_eq!(d.removed, ["button \"Đặt hàng\""]);
        assert_eq!(
            d.render(10).unwrap(),
            "Page changes:\n+ dialog \"Xác nhận\"\n+ button \"Đồng ý\"\n- button \"Đặt hàng\""
        );
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn same_page_has_the_same_fingerprint() {
        let t = tree(
            "http://x/",
            vec![el("link", "A", true), el("link", "A", true)],
        );
        let (a, b) = (PageDigest::of(&t), PageDigest::of(&t));
        assert_eq!(a.fingerprint(), b.fingerprint());
        assert_eq!(
            diff(&a, &b).render(5).unwrap(),
            "Page changes: none visible."
        );
    }

    #[test]
    fn text_changes_and_long_lists_are_summarized() {
        let a = PageDigest::of(&tree("http://x/", vec![el("StaticText", "0 sp", false)]));
        let b = PageDigest::of(&tree("http://x/", vec![el("StaticText", "1 sp", false)]));
        assert_eq!(
            diff(&a, &b).render(5).unwrap(),
            "Page changes:\n~ text or values changed"
        );

        let many: Vec<Element> = (0..8).map(|i| el("link", &format!("L{i}"), true)).collect();
        let c = PageDigest::of(&tree("http://x/", many));
        let text = diff(&a, &c).render(3).unwrap();
        assert!(text.ends_with("+ … and 5 more"), "{text}");

        let other = PageDigest::of(&tree("http://y/", vec![]));
        assert_eq!(
            diff(&a, &other).render(3),
            None,
            "a new page is read, not diffed"
        );
    }
}
