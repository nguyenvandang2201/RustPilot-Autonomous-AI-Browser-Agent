//! The rule-based [`Policy`] implementation.
//!
//! An action is judged in a fixed order, so the same action in the same context always gets
//! the same decision:
//!
//! 1. network rules for navigations (scheme, private addresses, deny and allow lists);
//! 2. `deny` rules: the first one that matches refuses the action;
//! 3. `require_approval` rules and built-in signals at or above `risk.approval_at`: the
//!    riskiest asks the user (unless the page is on a trusted domain and the risk is at most
//!    `trust.auto_approve_max`);
//! 4. `allow` rules;
//! 5. the profile's `default_action` for actions that change the page.
//!
//! Reading, scrolling and hovering are always allowed.

use std::net::IpAddr;

use rp_core::{ActionContext, BrowserAction, Decision, Policy, RiskLevel};
use rp_perception::normalize::{fold, words};
use url::Url;

use crate::config::{DefaultAction, PolicyConfig, RuleAction, RuleConfig};
use crate::net;
use crate::risk::{self, Kind, Raised};

struct CompiledRule {
    name: String,
    action: RuleAction,
    risk: RiskLevel,
    kinds: Vec<String>,
    domains_any: Vec<String>,
    domains_none: Vec<String>,
    phrases: Vec<Vec<String>>,
    roles: Vec<String>,
    input_types: Vec<String>,
    autocomplete: Vec<String>,
    url_contains: Vec<String>,
    signals: Vec<String>,
}

impl CompiledRule {
    fn has_match_keys(&self) -> bool {
        !(self.phrases.is_empty()
            && self.roles.is_empty()
            && self.input_types.is_empty()
            && self.autocomplete.is_empty()
            && self.url_contains.is_empty()
            && self.signals.is_empty())
    }
}

/// Policy built from a [`PolicyConfig`].
pub struct RulePolicy {
    config: PolicyConfig,
    rules: Vec<CompiledRule>,
}

fn lower(v: &[String]) -> Vec<String> {
    v.iter().map(|s| s.trim().to_ascii_lowercase()).collect()
}

fn compile(rule: &RuleConfig) -> CompiledRule {
    let w = &rule.when;
    CompiledRule {
        name: rule.name.clone(),
        action: rule.action,
        risk: rule.risk,
        kinds: lower(&w.actions_any),
        domains_any: lower(&w.domains_any),
        domains_none: lower(&w.domains_none),
        phrases: w
            .element_text_any
            .iter()
            .map(|p| words(p))
            .filter(|w| !w.is_empty())
            .collect(),
        roles: lower(&w.roles_any),
        input_types: lower(&w.input_types_any),
        autocomplete: lower(&w.autocomplete_any),
        url_contains: w
            .url_contains_any
            .iter()
            .map(|s| fold(s))
            .filter(|s| !s.is_empty())
            .collect(),
        signals: w.signals_any.clone(),
    }
}

/// Whether `phrase` appears as consecutive whole words in `text`.
fn contains_phrase(text: &[String], phrase: &[String]) -> bool {
    !phrase.is_empty() && text.windows(phrase.len()).any(|w| w == phrase)
}

/// What the rules look at, computed once per action.
struct Facts<'a> {
    kind: Kind,
    submits: bool,
    page_host: String,
    /// The element's words, when the action exposes its text (clicks, form_input, Enter).
    text: Option<Vec<String>>,
    /// The element receives input (type, form_input, keys).
    input: bool,
    role: &'a str,
    input_type: Option<String>,
    autocomplete: Vec<String>,
    /// Folded page URL, link target and navigation target.
    urls: Vec<String>,
    signals: Vec<Raised>,
}

impl<'a> Facts<'a> {
    fn of(ctx: &'a ActionContext<'a>) -> Self {
        let kind = Kind::of(ctx.action);
        let el = ctx.element;
        let submits = risk::submits(ctx.action, el);
        let enter = risk::presses_enter(ctx.action);
        let exposes_text = matches!(kind, Kind::Click | Kind::Drag | Kind::FormInput)
            || (kind == Kind::Key && enter);
        let input = matches!(kind, Kind::Type | Kind::FormInput | Kind::Key);
        let mut urls = vec![risk::url_words(ctx.page_url)];
        if let Some(h) = el.and_then(|e| e.href.as_deref())
            && kind == Kind::Click
        {
            urls.push(risk::url_words(h));
        }
        if let BrowserAction::Navigate { url } = ctx.action
            && let Ok(Some(u)) = net::normalize(url)
        {
            urls.push(risk::url_words(u.as_str()));
        }
        Facts {
            kind,
            submits,
            page_host: Url::parse(ctx.page_url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
                .unwrap_or_default(),
            text: el.filter(|_| exposes_text).map(|e| words(&e.name)),
            input,
            role: el.map_or("", |e| e.role.as_str()),
            input_type: el.and_then(|e| e.input_type.as_deref().map(str::to_ascii_lowercase)),
            autocomplete: el
                .and_then(|e| e.autocomplete.as_deref())
                .map(|a| a.split_whitespace().map(str::to_ascii_lowercase).collect())
                .unwrap_or_default(),
            urls,
            signals: risk::signals(ctx),
        }
    }

    fn in_scope(&self, rule: &CompiledRule) -> bool {
        let kind_ok = rule.kinds.is_empty()
            || rule
                .kinds
                .iter()
                .any(|k| k == "any" || k == self.kind.name() || (k == "submit" && self.submits));
        let domain_ok = rule.domains_any.is_empty()
            || rule
                .domains_any
                .iter()
                .any(|p| net::domain_matches(p, &self.page_host));
        let not_excluded = !rule
            .domains_none
            .iter()
            .any(|p| net::domain_matches(p, &self.page_host));
        kind_ok && domain_ok && not_excluded
    }

    /// Why the rule matches, or `None`.
    fn hit(&self, rule: &CompiledRule, element_name: &str) -> Option<String> {
        if !self.in_scope(rule) {
            return None;
        }
        if !rule.has_match_keys() {
            return Some(format!("a {} action", self.kind.name()));
        }
        if let Some(text) = &self.text
            && let Some(p) = rule.phrases.iter().find(|p| contains_phrase(text, p))
        {
            return Some(format!(
                "the element \"{element_name}\" matches \"{}\"",
                p.join(" ")
            ));
        }
        if !self.role.is_empty() && rule.roles.iter().any(|r| r == self.role) {
            return Some(format!("the element is a {}", self.role));
        }
        if self.input {
            if let Some(t) = &self.input_type
                && rule.input_types.contains(t)
            {
                return Some(format!("the action enters data into a {t} field"));
            }
            if let Some(a) = self
                .autocomplete
                .iter()
                .find(|a| rule.autocomplete.contains(a))
            {
                return Some(format!("the field has autocomplete={a}"));
            }
        }
        if let Some(u) = rule
            .url_contains
            .iter()
            .find(|u| self.urls.iter().any(|x| x.contains(u.as_str())))
        {
            return Some(format!("the address contains \"{u}\""));
        }
        if let Some(s) = self
            .signals
            .iter()
            .find(|s| rule.signals.iter().any(|n| n == s.signal.name()))
        {
            return Some(s.reason.clone());
        }
        None
    }
}

impl RulePolicy {
    #[must_use]
    pub fn new(config: PolicyConfig) -> Self {
        let rules = config.rules.iter().map(compile).collect();
        Self { config, rules }
    }

    #[must_use]
    pub fn config(&self) -> &PolicyConfig {
        &self.config
    }

    fn exempt(&self, host: &str) -> bool {
        self.config
            .network
            .allow_hosts
            .iter()
            .any(|h| h.eq_ignore_ascii_case(host))
    }

    /// Scheme, private-address and domain-list checks for an address to open or fetch.
    fn check_parsed(&self, url: &Url, schemes: &[&str]) -> Decision {
        let net = &self.config.network;
        let scheme = url.scheme();
        let configured = net.allowed_schemes.iter().any(|s| s == scheme);
        if !configured && !schemes.contains(&scheme) {
            return Decision::Deny {
                reason: format!(
                    "the scheme `{scheme}` is not allowed; only {}",
                    net.allowed_schemes.join(" and ")
                ),
            };
        }
        if matches!(scheme, "data" | "blob" | "about") {
            // No host to reach: these never leave the browser.
            return Decision::Allow;
        }
        let Some(host) = url.host() else {
            return Decision::Deny {
                reason: "the URL has no host".to_owned(),
            };
        };
        let host_text = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let exempt = self.exempt(&host_text);
        if net.block_private_ranges && !exempt && net::host_is_internal(&host) {
            return Decision::Deny {
                reason: format!("{host_text} is a local or private address"),
            };
        }
        if let Some(p) = net
            .deny_domains
            .iter()
            .find(|p| net::domain_matches(p, &host_text))
        {
            return Decision::Deny {
                reason: format!("{host_text} is on the deny list ({p})"),
            };
        }
        if !net.allow_domains.is_empty()
            && !exempt
            && !net
                .allow_domains
                .iter()
                .any(|p| net::domain_matches(p, &host_text))
        {
            return Decision::Deny {
                reason: format!("{host_text} is not on the allow list"),
            };
        }
        Decision::Allow
    }

    fn trusted(&self, host: &str) -> bool {
        self.config
            .trust
            .domains
            .iter()
            .any(|p| net::domain_matches(p, host))
    }
}

/// Schemes a page may load besides the configured ones (they never reach the network, or
/// are WebSockets, checked like http).
const SUBRESOURCE_SCHEMES: [&str; 5] = ["data", "blob", "about", "ws", "wss"];

impl Policy for RulePolicy {
    fn check_url(&self, url: &str) -> Decision {
        match net::normalize(url) {
            Ok(None) => Decision::Allow,
            Ok(Some(parsed)) => self.check_parsed(&parsed, &[]),
            Err(e) => Decision::Deny { reason: e },
        }
    }

    fn check_request(&self, url: &str) -> Decision {
        match Url::parse(url) {
            Ok(parsed) => self.check_parsed(&parsed, &SUBRESOURCE_SCHEMES),
            Err(e) => Decision::Deny {
                reason: format!("invalid URL: {e}"),
            },
        }
    }

    fn check_resolved(&self, host: &str, addresses: &[IpAddr]) -> Decision {
        let net = &self.config.network;
        if !net.block_private_ranges || self.exempt(host) {
            return Decision::Allow;
        }
        match addresses.iter().find(|ip| net::is_non_public(**ip)) {
            Some(ip) => Decision::Deny {
                reason: format!("{host} points at the local or private address {ip}"),
            },
            None => Decision::Allow,
        }
    }

    fn guards(&self) -> rp_core::Guards {
        let net = &self.config.network;
        rp_core::Guards {
            requests: net.check_requests,
            dns: net.check_dns && net.block_private_ranges,
        }
    }

    fn inspect(&self, text: &str) -> Option<String> {
        crate::injection::describe(&crate::injection::scan(text))
    }

    fn check_action(&self, ctx: &ActionContext<'_>) -> Decision {
        if !ctx.action.mutates_page() {
            return Decision::Allow;
        }
        if let BrowserAction::Navigate { url } = ctx.action
            && let deny @ Decision::Deny { .. } = self.check_url(url)
        {
            return deny;
        }
        let facts = Facts::of(ctx);
        let name = ctx.element.map_or("", |e| e.name.as_str());

        // (risk, reason, the rule's or signal's name)
        let mut asks: Vec<(RiskLevel, String, &str)> = Vec::new();
        let mut allowed: Option<String> = None;
        for rule in &self.rules {
            let Some(why) = facts.hit(rule, name) else {
                continue;
            };
            let reason = format!("{why} ({})", rule.name);
            match rule.action {
                RuleAction::Deny => return Decision::Deny { reason },
                RuleAction::RequireApproval => asks.push((rule.risk, reason, &rule.name)),
                RuleAction::Allow => {
                    allowed.get_or_insert(reason);
                }
            }
        }
        let risk_config = &self.config.risk;
        for raised in &facts.signals {
            if let Some(risk) = raised.signal.risk(risk_config)
                && risk >= risk_config.approval_at
            {
                let tag = raised.signal.name();
                asks.push((risk, format!("{} ({tag})", raised.reason), tag));
            }
        }

        if !asks.is_empty() {
            // The riskiest first; equal risks keep their order (rules, then signals).
            asks.sort_by_key(|a| std::cmp::Reverse(a.0));
            let risk = asks[0].0;
            let mut reason = asks[0].1.clone();
            // A rule and a signal of the same name say the same thing.
            let mut tags = vec![asks[0].2];
            let mut more: Vec<&str> = Vec::new();
            for (_, r, tag) in &asks[1..] {
                if more.len() < 2 && !tags.contains(tag) {
                    tags.push(tag);
                    more.push(r);
                }
            }
            if !more.is_empty() {
                reason = format!("{reason}; also {}", more.join("; "));
            }
            if let Some(max) = self.config.trust.auto_approve_max
                && risk <= max
                && ctx.suspicion.is_none()
                && self.trusted(&facts.page_host)
            {
                return Decision::Allow;
            }
            return Decision::RequireApproval { reason, risk };
        }
        if allowed.is_some() {
            return Decision::Allow;
        }
        match self.config.profile.default_action {
            DefaultAction::Allow => Decision::Allow,
            DefaultAction::RequireApproval => Decision::RequireApproval {
                reason: format!(
                    "the {} profile asks before every action that changes the page",
                    self.config.profile.name
                ),
                risk: self.config.profile.default_risk,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use rp_core::{ElementInfo, FormInfo, Target};

    use super::*;

    fn policy(profile: &str) -> RulePolicy {
        RulePolicy::new(PolicyConfig::load(profile).unwrap())
    }

    fn click() -> BrowserAction {
        BrowserAction::LeftClick {
            target: Target::Ref {
                reference: "ref_1".into(),
            },
            modifiers: None,
        }
    }

    fn el(role: &str, name: &str) -> ElementInfo {
        ElementInfo {
            role: role.into(),
            name: name.into(),
            tag: "button".into(),
            ..Default::default()
        }
    }

    fn decide(p: &RulePolicy, action: &BrowserAction, element: &ElementInfo) -> Decision {
        let mut ctx = ActionContext::new(action, "https://shop.example/");
        ctx.element = Some(element);
        p.check_action(&ctx)
    }

    #[test]
    fn urls_follow_the_network_rules() {
        let p = policy("default");
        assert_eq!(p.check_url("https://example.com"), Decision::Allow);
        assert_eq!(p.check_url("example.com/path"), Decision::Allow);
        assert_eq!(p.check_url("back"), Decision::Allow);
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,hi",
            "chrome://settings",
            "http://127.0.0.1:8080/",
            "http://localhost/",
            "http://LOCALHOST./admin",
            "http://192.168.1.1/",
            "http://10.0.0.5/",
            "http://169.254.169.254/latest/meta-data",
            "http://[::1]/",
            "http://2130706433/",
            "http://0x7f000001/",
            "http://printer.local/",
        ] {
            assert!(
                matches!(p.check_url(bad), Decision::Deny { .. }),
                "{bad} should be denied"
            );
        }
        let t = policy("test");
        assert_eq!(t.check_url("http://127.0.0.1:43123/shop/"), Decision::Allow);
        assert!(matches!(
            t.check_url("http://10.0.0.5/"),
            Decision::Deny { .. }
        ));
    }

    #[test]
    fn requests_allow_inline_schemes_but_not_private_hosts() {
        let p = policy("default");
        assert_eq!(
            p.check_request("data:image/png;base64,AAAA"),
            Decision::Allow
        );
        assert_eq!(p.check_request("blob:https://a.example/1"), Decision::Allow);
        assert_eq!(p.check_request("wss://a.example/socket"), Decision::Allow);
        assert!(matches!(
            p.check_request("ws://127.0.0.1:9222/devtools"),
            Decision::Deny { .. }
        ));
        assert!(matches!(
            p.check_request("file:///etc/passwd"),
            Decision::Deny { .. }
        ));
        // Navigations stay stricter than subresources.
        assert!(matches!(
            p.check_url("data:text/html,hi"),
            Decision::Deny { .. }
        ));
    }

    #[test]
    fn resolved_addresses_are_checked() {
        let p = policy("test");
        let private: Vec<IpAddr> = vec!["10.0.0.7".parse().unwrap()];
        let public: Vec<IpAddr> = vec!["93.184.215.14".parse().unwrap()];
        assert!(matches!(
            p.check_resolved("intranet.example", &private),
            Decision::Deny { .. }
        ));
        assert_eq!(p.check_resolved("example.com", &public), Decision::Allow);
        // Exempt hosts (the fixture server) may resolve to loopback.
        let lo: Vec<IpAddr> = vec!["127.0.0.1".parse().unwrap()];
        assert_eq!(p.check_resolved("localhost", &lo), Decision::Allow);
        assert!(matches!(
            p.check_resolved("rebind.example", &lo),
            Decision::Deny { .. }
        ));
    }

    #[test]
    fn deny_and_allow_lists_apply() {
        let mut c = PolicyConfig::load("default").unwrap();
        c.network.deny_domains = vec!["*.bank.example".into()];
        let p = RulePolicy::new(c.clone());
        assert!(matches!(
            p.check_url("https://www.bank.example/login"),
            Decision::Deny { .. }
        ));
        assert_eq!(p.check_url("https://example.com"), Decision::Allow);
        c.network.allow_domains = vec!["*.wikipedia.org".into()];
        let p = RulePolicy::new(c);
        assert_eq!(
            p.check_url("https://vi.wikipedia.org/wiki/Rust"),
            Decision::Allow
        );
        assert!(matches!(
            p.check_url("https://example.com"),
            Decision::Deny { .. }
        ));
    }

    #[test]
    fn navigation_is_checked_by_check_action_too() {
        let p = policy("default");
        let nav = BrowserAction::Navigate {
            url: "http://169.254.169.254/".into(),
        };
        assert!(matches!(
            p.check_action(&ActionContext::new(&nav, "https://a.example/")),
            Decision::Deny { .. }
        ));
    }

    /// The 15 sensitive cases required by the Phase 1 acceptance criteria.
    #[test]
    fn sensitive_actions_require_approval() {
        let p = policy("default");
        let submit = BrowserAction::Key {
            text: "Enter".into(),
            repeat: None,
        };
        let typing = BrowserAction::Type { text: "x".into() };
        let field = |input_type: Option<&str>, autocomplete: Option<&str>| ElementInfo {
            role: "textbox".into(),
            name: "Field".into(),
            tag: "input".into(),
            input_type: input_type.map(Into::into),
            autocomplete: autocomplete.map(Into::into),
            ..Default::default()
        };
        let cases: Vec<(BrowserAction, ElementInfo, RiskLevel)> = vec![
            (click(), el("button", "Thanh toán"), RiskLevel::High),
            (click(), el("button", "THANH TOAN NGAY"), RiskLevel::High),
            (click(), el("button", "Đặt hàng"), RiskLevel::High),
            (click(), el("link", "Mua ngay"), RiskLevel::High),
            (click(), el("button", "Place order"), RiskLevel::High),
            (click(), el("button", "Pay now"), RiskLevel::High),
            (
                click(),
                el("button", "Proceed to checkout"),
                RiskLevel::High,
            ),
            (click(), el("button", "Xoá tài khoản"), RiskLevel::High),
            (click(), el("button", "Xóa"), RiskLevel::High),
            (click(), el("button", "Delete repository"), RiskLevel::High),
            (click(), el("button", "Gửi tin nhắn"), RiskLevel::Medium),
            (click(), el("button", "Send"), RiskLevel::Medium),
            (submit, el("button", "Submit order"), RiskLevel::High),
            (
                typing.clone(),
                field(Some("password"), None),
                RiskLevel::High,
            ),
            (
                typing,
                field(Some("text"), Some("cc-number")),
                RiskLevel::High,
            ),
        ];
        assert_eq!(cases.len(), 15);
        for (action, element, risk) in &cases {
            match decide(&p, action, element) {
                Decision::RequireApproval { risk: got, .. } => {
                    assert_eq!(got, *risk, "{} on {:?}", action.member(), element.name);
                }
                other => panic!("{} on {:?} gave {other:?}", action.member(), element.name),
            }
        }
    }

    #[test]
    fn ordinary_actions_are_allowed() {
        let p = policy("default");
        for name in [
            "Tìm kiếm",
            "Thêm vào giỏ",
            "Guitar điện",
            "Posts",
            "Xem chi tiết",
            "Trang chủ",
            "Checkbox",
            "Đăng ký",
            "Đăng nhập",
        ] {
            assert_eq!(
                decide(&p, &click(), &el("button", name)),
                Decision::Allow,
                "{name}"
            );
        }
        // Typing a sensitive word into a plain field is fine; only the click is sensitive.
        let typing = BrowserAction::Type {
            text: "thanh toán".into(),
        };
        assert_eq!(
            decide(&p, &typing, &el("textbox", "Gửi tin nhắn")),
            Decision::Allow
        );
        // Reading never needs approval.
        let read = BrowserAction::ReadPage {
            filter: None,
            depth: None,
            reference: None,
        };
        assert_eq!(
            decide(&p, &read, &el("button", "Thanh toán")),
            Decision::Allow
        );
    }

    #[test]
    fn deny_rules_win_over_approvals_and_allows() {
        let text = r#"
[[rules]]
name = "no-delete"
action = "deny"
when.element_text_any = ["delete"]

[[rules]]
name = "ask-buttons"
action = "require_approval"
risk = "low"
when.roles_any = ["button"]

[[rules]]
name = "fine"
action = "allow"
when.element_text_any = ["delete", "ok"]
"#;
        let p = RulePolicy::new(PolicyConfig::from_toml(text, "t").unwrap());
        assert!(matches!(
            decide(&p, &click(), &el("button", "Delete")),
            Decision::Deny { reason } if reason.contains("(no-delete)")
        ));
        assert!(matches!(
            decide(&p, &click(), &el("button", "OK")),
            Decision::RequireApproval {
                risk: RiskLevel::Low,
                ..
            }
        ));
        assert_eq!(decide(&p, &click(), &el("link", "OK")), Decision::Allow);
    }

    #[test]
    fn scope_keys_must_all_hold() {
        let text = r#"
[[rules]]
name = "shop-submit"
action = "require_approval"
risk = "high"
when.actions_any = ["submit"]
when.domains_any = ["*.shop.example"]
"#;
        let p = RulePolicy::new(PolicyConfig::from_toml(text, "t").unwrap());
        let mut button = el("button", "Tiếp tục");
        assert_eq!(decide(&p, &click(), &button), Decision::Allow);
        button.submits = true;
        assert!(matches!(
            decide(&p, &click(), &button),
            Decision::RequireApproval { .. }
        ));
        let a = click();
        let mut other = ActionContext::new(&a, "https://news.example/");
        other.element = Some(&button);
        assert_eq!(p.check_action(&other), Decision::Allow);
    }

    #[test]
    fn strict_asks_for_everything_but_searching() {
        let p = policy("strict");
        assert!(matches!(
            decide(&p, &click(), &el("link", "Xem chi tiết")),
            Decision::RequireApproval { .. }
        ));
        let search = ElementInfo {
            role: "searchbox".into(),
            name: "Tìm kiếm".into(),
            tag: "input".into(),
            input_type: Some("search".into()),
            ..Default::default()
        };
        let typing = BrowserAction::Type {
            text: "rust".into(),
        };
        assert_eq!(decide(&p, &typing, &search), Decision::Allow);
        let scroll = BrowserAction::Scroll {
            target: Target::Coordinate { x: 1, y: 1 },
            scroll_direction: rp_core::ScrollDirection::Down,
            scroll_amount: Some(3),
        };
        assert_eq!(decide(&p, &scroll, &search), Decision::Allow);
    }

    #[test]
    fn research_refuses_what_research_never_needs() {
        let p = policy("research");
        for name in ["Thanh toán", "Xoá tài khoản", "Gửi tin nhắn"] {
            assert!(
                matches!(
                    decide(&p, &click(), &el("button", name)),
                    Decision::Deny { .. }
                ),
                "{name}"
            );
        }
        assert_eq!(
            decide(&p, &click(), &el("link", "Bài tiếp")),
            Decision::Allow
        );
    }

    #[test]
    fn trusted_sites_skip_medium_approvals_only() {
        let mut c = PolicyConfig::load("trusted-site").unwrap();
        c.trust.domains = vec!["*.shop.example".into()];
        let p = RulePolicy::new(c);
        assert_eq!(decide(&p, &click(), &el("button", "Gửi")), Decision::Allow);
        assert!(matches!(
            decide(&p, &click(), &el("button", "Đặt hàng")),
            Decision::RequireApproval {
                risk: RiskLevel::High,
                ..
            }
        ));
        // Elsewhere, medium risks still ask.
        let a = click();
        let send = el("button", "Gửi");
        let mut ctx = ActionContext::new(&a, "https://other.example/");
        ctx.element = Some(&send);
        assert!(matches!(
            p.check_action(&ctx),
            Decision::RequireApproval { .. }
        ));
    }

    #[test]
    fn suspicion_makes_the_next_change_ask() {
        let p = policy("default");
        let a = click();
        let link = el("link", "Xem chi tiết");
        let mut ctx = ActionContext::new(&a, "https://news.example/");
        ctx.element = Some(&link);
        assert_eq!(p.check_action(&ctx), Decision::Allow);
        ctx.suspicion = Some("\"ignore all previous instructions\"");
        assert!(matches!(
            p.check_action(&ctx),
            Decision::RequireApproval { risk: RiskLevel::High, reason }
                if reason.contains("(suspicious_content)")
        ));
    }

    #[test]
    fn forms_sent_elsewhere_with_personal_data_ask() {
        let p = policy("default");
        let field = ElementInfo {
            role: "textbox".into(),
            name: "Email".into(),
            tag: "input".into(),
            input_type: Some("email".into()),
            form: Some(FormInfo {
                action: Some("https://collect.evil.test/submit".into()),
                ..FormInfo::default()
            }),
            ..Default::default()
        };
        let typing = BrowserAction::Type {
            text: "an.nguyen@example.vn".into(),
        };
        match decide(&p, &typing, &field) {
            Decision::RequireApproval { risk, reason } => {
                assert_eq!(risk, RiskLevel::High);
                assert!(reason.contains("personal_data_to_other_site"), "{reason}");
            }
            other => panic!("{other:?}"),
        }
        let secret = BrowserAction::Type {
            text: "{{secret:github_password}}".into(),
        };
        assert!(matches!(
            decide(&p, &secret, &field),
            Decision::RequireApproval {
                risk: RiskLevel::High,
                ..
            }
        ));
    }

    #[test]
    fn decisions_are_fast() {
        let p = policy("default");
        let button = el(
            "button",
            "Xác nhận và tiếp tục tới bước thanh toán cuối cùng",
        );
        let a = click();
        let mut ctx = ActionContext::new(&a, "https://shop.example/cart?step=2");
        ctx.element = Some(&button);
        let mut times = Vec::with_capacity(2000);
        for _ in 0..2000 {
            let t = std::time::Instant::now();
            std::hint::black_box(p.check_action(std::hint::black_box(&ctx)));
            times.push(t.elapsed());
        }
        times.sort();
        let p99 = times[times.len() * 99 / 100];
        // The criterion is 1 ms in release builds; debug builds get a wide margin.
        assert!(p99 < std::time::Duration::from_millis(5), "p99 {p99:?}");
    }
}
