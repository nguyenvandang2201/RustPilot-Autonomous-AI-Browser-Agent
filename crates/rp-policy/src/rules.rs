//! The rule-based [`Policy`] implementation.

use rp_core::{ActionContext, BrowserAction, Decision, ElementInfo, Policy, RiskLevel};
use rp_perception::normalize::words;
use url::Url;

use crate::config::{PolicyConfig, RuleAction, RuleConfig};
use crate::net;

struct CompiledRule {
    name: String,
    phrases: Vec<Vec<String>>,
    input_types: Vec<String>,
    autocomplete: Vec<String>,
    action: RuleAction,
    risk: RiskLevel,
}

/// Policy built from a [`PolicyConfig`].
pub struct RulePolicy {
    config: PolicyConfig,
    rules: Vec<CompiledRule>,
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

    fn check_parsed(&self, url: &Url) -> Decision {
        let net = &self.config.network;
        if !net.allowed_schemes.iter().any(|s| s == url.scheme()) {
            return Decision::Deny {
                reason: format!(
                    "the scheme `{}` is not allowed; only http and https",
                    url.scheme()
                ),
            };
        }
        let Some(host) = url.host() else {
            return Decision::Deny {
                reason: "the URL has no host".to_owned(),
            };
        };
        let host_text = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let exempt = net
            .allow_hosts
            .iter()
            .any(|h| h.eq_ignore_ascii_case(&host_text));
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
}

fn compile(rule: &RuleConfig) -> CompiledRule {
    CompiledRule {
        name: rule.name.clone(),
        phrases: rule
            .element_text_any
            .iter()
            .map(|p| words(p))
            .filter(|w| !w.is_empty())
            .collect(),
        input_types: rule
            .input_types_any
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .collect(),
        autocomplete: rule
            .autocomplete_any
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .collect(),
        action: rule.action,
        risk: rule.risk,
    }
}

/// Whether `phrase` appears as consecutive whole words in `text`.
fn contains_phrase(text: &[String], phrase: &[String]) -> bool {
    !phrase.is_empty() && text.windows(phrase.len()).any(|w| w == phrase)
}

/// Which parts of the element a given action exposes to the rules.
#[derive(Clone, Copy)]
struct Exposure {
    /// The element's text is acted on (clicks, form_input, Enter on a button).
    text: bool,
    /// The element receives input (type, form_input, keys).
    input: bool,
}

fn exposure(action: &BrowserAction) -> Option<Exposure> {
    match action {
        BrowserAction::LeftClick { .. }
        | BrowserAction::RightClick { .. }
        | BrowserAction::MiddleClick { .. }
        | BrowserAction::DoubleClick { .. }
        | BrowserAction::TripleClick { .. }
        | BrowserAction::LeftMouseUp { .. }
        | BrowserAction::LeftClickDrag { .. } => Some(Exposure {
            text: true,
            input: false,
        }),
        BrowserAction::FormInput { .. } => Some(Exposure {
            text: true,
            input: true,
        }),
        BrowserAction::Type { .. } => Some(Exposure {
            text: false,
            input: true,
        }),
        BrowserAction::Key { text, .. } => {
            let submits = text.split_whitespace().any(|k| {
                k.eq_ignore_ascii_case("enter") || k.eq_ignore_ascii_case("return") || k == "space"
            });
            Some(Exposure {
                text: submits,
                input: true,
            })
        }
        _ => None,
    }
}

fn rule_hits(rule: &CompiledRule, el: &ElementInfo, exp: Exposure) -> Option<String> {
    if exp.text && !rule.phrases.is_empty() {
        let text = words(&el.name);
        if let Some(p) = rule.phrases.iter().find(|p| contains_phrase(&text, p)) {
            return Some(format!(
                "the element \"{}\" matches \"{}\" ({})",
                el.name,
                p.join(" "),
                rule.name
            ));
        }
    }
    if exp.input {
        if let Some(t) = el.input_type.as_deref().map(str::to_ascii_lowercase)
            && rule.input_types.contains(&t)
        {
            return Some(format!(
                "the action enters data into a {t} field ({})",
                rule.name
            ));
        }
        if let Some(a) = el.autocomplete.as_deref().map(str::to_ascii_lowercase)
            && rule
                .autocomplete
                .iter()
                .any(|x| a.split_whitespace().any(|tok| tok == x))
        {
            return Some(format!("the field has autocomplete={a} ({})", rule.name));
        }
    }
    None
}

impl Policy for RulePolicy {
    fn check_url(&self, url: &str) -> Decision {
        match net::normalize(url) {
            Ok(None) => Decision::Allow,
            Ok(Some(parsed)) => self.check_parsed(&parsed),
            Err(e) => Decision::Deny { reason: e },
        }
    }

    fn check_action(&self, ctx: &ActionContext<'_>) -> Decision {
        let (Some(exp), Some(el)) = (exposure(ctx.action), ctx.element) else {
            return Decision::Allow;
        };
        let mut worst: Option<(RiskLevel, String)> = None;
        for rule in &self.rules {
            let Some(reason) = rule_hits(rule, el, exp) else {
                continue;
            };
            if rule.action == RuleAction::Deny {
                return Decision::Deny { reason };
            }
            if worst.as_ref().is_none_or(|(r, _)| rule.risk > *r) {
                worst = Some((rule.risk, reason));
            }
        }
        match worst {
            Some((risk, reason)) => Decision::RequireApproval { reason, risk },
            None => Decision::Allow,
        }
    }
}

#[cfg(test)]
mod tests {
    use rp_core::Target;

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
        p.check_action(&ActionContext {
            action,
            page_url: "https://shop.example/",
            element: Some(element),
        })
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
}
