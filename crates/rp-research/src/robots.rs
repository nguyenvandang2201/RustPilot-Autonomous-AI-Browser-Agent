//! robots.txt (RFC 9309): whether research may open a path.
//!
//! The group for the most specific matching user agent applies, else the `*` group. Within it
//! the longest matching rule wins, and `Allow` wins a tie. `*` matches any characters and a
//! final `$` anchors the end. `Crawl-delay` is read too (not in the RFC, common in practice).

use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    allow: bool,
    pattern: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Group {
    agents: Vec<String>,
    rules: Vec<Rule>,
    crawl_delay: Option<Duration>,
}

/// A parsed robots.txt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Robots {
    groups: Vec<Group>,
}

/// The most of a robots.txt that is read (RFC 9309 asks for at least 500 KiB).
pub const MAX_ROBOTS_BYTES: usize = 512 * 1024;

impl Robots {
    /// Allows everything (no robots.txt, or it could not be read with a 4xx status).
    #[must_use]
    pub fn allow_all() -> Self {
        Self::default()
    }

    /// Disallows everything (the server failed with a 5xx status: RFC 9309 says to assume
    /// complete disallow).
    #[must_use]
    pub fn disallow_all() -> Self {
        Self {
            groups: vec![Group {
                agents: vec!["*".into()],
                rules: vec![Rule {
                    allow: false,
                    pattern: "/".into(),
                }],
                crawl_delay: None,
            }],
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Self {
        let text = if text.len() > MAX_ROBOTS_BYTES {
            let mut end = MAX_ROBOTS_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            &text[..end]
        } else {
            text
        };
        let mut groups: Vec<Group> = Vec::new();
        let mut cur: Option<Group> = None;
        let mut last_was_agent = false;
        for raw in text.lines() {
            let line = raw.split('#').next().unwrap_or("").trim();
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            match key.as_str() {
                "user-agent" => {
                    if !last_was_agent {
                        if let Some(g) = cur.take() {
                            groups.push(g);
                        }
                        cur = Some(Group::default());
                    }
                    if let Some(g) = cur.as_mut() {
                        g.agents.push(value.to_ascii_lowercase());
                    }
                    last_was_agent = true;
                }
                "allow" | "disallow" => {
                    last_was_agent = false;
                    let Some(g) = cur.as_mut() else { continue };
                    // An empty Disallow allows everything: no rule.
                    if value.is_empty() {
                        continue;
                    }
                    g.rules.push(Rule {
                        allow: key == "allow",
                        pattern: value.to_owned(),
                    });
                }
                "crawl-delay" => {
                    last_was_agent = false;
                    if let (Some(g), Ok(secs)) = (cur.as_mut(), value.parse::<f64>())
                        && secs.is_finite()
                        && secs >= 0.0
                    {
                        g.crawl_delay = Some(Duration::from_secs_f64(secs.min(60.0)));
                    }
                }
                _ => last_was_agent = false,
            }
        }
        if let Some(g) = cur {
            groups.push(g);
        }
        Self { groups }
    }

    /// The group for `agent` (product token, such as `RustPilot`), merging groups that name
    /// it, else those for `*`.
    fn rules_for(&self, agent: &str) -> (Vec<&Rule>, Option<Duration>) {
        let agent = agent.to_ascii_lowercase();
        let named: Vec<&Group> = self
            .groups
            .iter()
            .filter(|g| {
                g.agents
                    .iter()
                    .any(|a| a != "*" && agent.starts_with(a.as_str()))
            })
            .collect();
        let chosen = if named.is_empty() {
            self.groups
                .iter()
                .filter(|g| g.agents.iter().any(|a| a == "*"))
                .collect()
        } else {
            named
        };
        let delay = chosen.iter().filter_map(|g| g.crawl_delay).max();
        (chosen.into_iter().flat_map(|g| &g.rules).collect(), delay)
    }

    /// Whether `agent` may fetch `path` (path plus query, starting with `/`).
    #[must_use]
    pub fn allows(&self, agent: &str, path: &str) -> bool {
        let path = if path.is_empty() { "/" } else { path };
        if path == "/robots.txt" {
            return true;
        }
        let (rules, _) = self.rules_for(agent);
        let mut best: Option<(usize, bool)> = None;
        for r in rules {
            if matches(&r.pattern, path) {
                let len = r.pattern.len();
                best = match best {
                    Some((l, a)) if l > len || (l == len && a) => Some((l, a)),
                    _ => Some((len, r.allow)),
                };
            }
        }
        best.is_none_or(|(_, allow)| allow)
    }

    /// The `Crawl-delay` for `agent`, if the file sets one (capped at 60 s).
    #[must_use]
    pub fn crawl_delay(&self, agent: &str) -> Option<Duration> {
        self.rules_for(agent).1
    }
}

/// Percent-decodes unreserved characters so `/%7Ea` and `/~a` compare equal.
fn decode_unreserved(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            let hex = |b: u8| char::from(b).to_digit(16).unwrap_or(0) as u8;
            let v = hex(bytes[i + 1]) * 16 + hex(bytes[i + 2]);
            if v.is_ascii_alphanumeric() || matches!(v, b'-' | b'.' | b'_' | b'~') {
                out.push(char::from(v));
                i += 3;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Robots pattern matching: `*` is any run of characters, a final `$` anchors the end.
fn matches(pattern: &str, path: &str) -> bool {
    let pattern = decode_unreserved(pattern);
    let path = decode_unreserved(path);
    let (pattern, anchored) = match pattern.strip_suffix('$') {
        Some(p) => (p.to_owned(), true),
        None => (pattern, false),
    };
    let parts: Vec<&str> = pattern.split('*').collect();
    let first = parts.first().copied().unwrap_or("");
    if !path.starts_with(first) {
        return false;
    }
    let mut pos = first.len();
    if parts.len() == 1 {
        return !anchored || pos == path.len();
    }
    for part in &parts[1..parts.len() - 1] {
        match path[pos..].find(part) {
            Some(at) => pos += at + part.len(),
            None => return false,
        }
    }
    let last = parts.last().copied().unwrap_or("");
    if anchored {
        path.len() >= pos + last.len() && path[pos..].ends_with(last)
    } else {
        path[pos..].contains(last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "\
# comment
User-agent: *
Disallow: /private/
Allow: /private/open$
Disallow: /*.pdf$
Crawl-delay: 2

User-agent: BadBot
User-agent: OtherBot
Disallow: /

User-agent: rustpilot
Disallow: /no-agents/
Allow: /
";

    #[test]
    fn follows_the_rfc_rules() {
        let r = Robots::parse(FILE);
        assert!(r.allows("SomeAgent", "/"));
        assert!(!r.allows("SomeAgent", "/private/x"));
        assert!(r.allows("SomeAgent", "/private/open"));
        assert!(!r.allows("SomeAgent", "/private/open/more"));
        assert!(!r.allows("SomeAgent", "/docs/a.pdf"));
        assert!(r.allows("SomeAgent", "/docs/a.pdf?x=1"));
        assert!(!r.allows("BadBot/2.0", "/anything"));
        assert!(!r.allows("otherbot", "/"));
        assert!(
            r.allows("RustPilot/0.1", "/private/x"),
            "its own group replaces *"
        );
        assert!(!r.allows("RustPilot/0.1", "/no-agents/1"));
        assert!(r.allows("BadBot", "/robots.txt"));
        assert_eq!(r.crawl_delay("x"), Some(Duration::from_secs(2)));
        assert_eq!(r.crawl_delay("RustPilot"), None);
    }

    #[test]
    fn edge_cases() {
        assert!(Robots::parse("").allows("a", "/x"));
        assert!(Robots::parse("User-agent: *\nDisallow:\n").allows("a", "/x"));
        assert!(!Robots::disallow_all().allows("a", "/x"));
        let r = Robots::parse("User-agent: *\nDisallow: /a\nAllow: /a\n");
        assert!(r.allows("x", "/a/b"), "allow wins a tie");
        let r = Robots::parse("User-agent: *\nDisallow: /%7Euser/\n");
        assert!(!r.allows("x", "/~user/page"));
        let r = Robots::parse("User-agent: *\nDisallow: /*/edit\n");
        assert!(!r.allows("x", "/wiki/edit"));
        assert!(r.allows("x", "/wiki/view"));
        // Not a panic on odd input.
        let r = Robots::parse("User-agent: *\nDisallow: /%E\nDisallow: /é*$\n");
        assert!(r.allows("x", "/b"));
    }
}
