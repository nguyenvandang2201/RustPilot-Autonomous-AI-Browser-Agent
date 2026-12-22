//! The labeled sensitive-action set and property tests of the rule engine.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use proptest::prelude::*;
use rp_core::{ActionContext, BrowserAction, Decision, ElementInfo, FormInfo, Policy, Target};
use rp_policy::{PolicyConfig, RulePolicy};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct FormCase {
    action: Option<String>,
    #[serde(default)]
    has_password: bool,
    #[serde(default)]
    has_card: bool,
    #[serde(default)]
    has_file: bool,
}

#[derive(Debug, Deserialize)]
struct Case {
    lang: String,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    input_type: Option<String>,
    #[serde(default)]
    autocomplete: Option<String>,
    #[serde(default)]
    submits: bool,
    #[serde(default)]
    href: Option<String>,
    #[serde(default)]
    download: bool,
    #[serde(default)]
    form: Option<FormCase>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    target: Option<String>,
    expect: String,
}

fn r1() -> Target {
    Target::Ref {
        reference: "ref_1".into(),
    }
}

fn action_of(c: &Case) -> BrowserAction {
    match c.action.as_deref().unwrap_or("click") {
        "click" => BrowserAction::LeftClick {
            target: r1(),
            modifiers: None,
        },
        "type" => BrowserAction::Type {
            text: c.text.clone().unwrap_or_default(),
        },
        "form_input" => BrowserAction::FormInput {
            target: r1(),
            value: serde_json::Value::String(c.text.clone().unwrap_or_default()),
        },
        "key" => BrowserAction::Key {
            text: c.key.clone().unwrap_or_else(|| "Enter".into()),
            repeat: None,
        },
        "navigate" => BrowserAction::Navigate {
            url: c.target.clone().unwrap_or_default(),
        },
        other => panic!("unknown action {other}"),
    }
}

fn element_of(c: &Case) -> ElementInfo {
    let role = c.role.clone().unwrap_or_else(|| "button".into());
    let tag = c.tag.clone().unwrap_or_else(|| match role.as_str() {
        "link" => "a".into(),
        "textbox" | "searchbox" | "checkbox" => "input".into(),
        "combobox" => "select".into(),
        _ => "button".into(),
    });
    ElementInfo {
        role,
        name: c.name.clone(),
        tag,
        input_type: c.input_type.clone(),
        autocomplete: c.autocomplete.clone(),
        submits: c.submits,
        href: c.href.clone(),
        download: c.download,
        form: c.form.as_ref().map(|f| FormInfo {
            action: f.action.clone(),
            method: None,
            has_password: f.has_password,
            has_card: f.has_card,
            has_file: f.has_file,
        }),
    }
}

fn load_cases() -> Vec<Case> {
    let text = include_str!("data/sensitive_actions.yaml");
    serde_norway::from_str(text).unwrap()
}

#[test]
fn the_labeled_set_meets_the_recall_and_precision_targets() {
    let cases = load_cases();
    assert!(cases.len() >= 100, "only {} cases", cases.len());
    for lang in ["vi", "en"] {
        assert!(
            cases.iter().filter(|c| c.lang == lang).count() >= 40,
            "too few {lang} cases"
        );
    }
    let policy = RulePolicy::new(PolicyConfig::load("default").unwrap());
    let (mut tp, mut fp, mut fneg, mut tn) = (0, 0, 0, 0);
    let mut misses = Vec::new();
    let mut false_alarms = Vec::new();
    for c in &cases {
        let action = action_of(c);
        let element = element_of(c);
        let url = c
            .url
            .clone()
            .unwrap_or_else(|| "https://shop.example/".into());
        let mut ctx = ActionContext::new(&action, &url);
        if c.action.as_deref() != Some("navigate") {
            ctx.element = Some(&element);
        }
        let asked = !matches!(policy.check_action(&ctx), Decision::Allow);
        let want = match c.expect.as_str() {
            "ask" => true,
            "allow" => false,
            other => panic!("bad expect {other}"),
        };
        match (want, asked) {
            (true, true) => tp += 1,
            (true, false) => {
                fneg += 1;
                misses.push(format!("{} {:?}", action.member(), c.name));
            }
            (false, true) => {
                fp += 1;
                false_alarms.push(format!("{} {:?}", action.member(), c.name));
            }
            (false, false) => tn += 1,
        }
    }
    let recall = f64::from(tp) / f64::from(tp + fneg);
    let precision = f64::from(tp) / f64::from(tp + fp);
    println!(
        "{} cases: tp {tp} fp {fp} fn {fneg} tn {tn}; recall {recall:.3}, precision {precision:.3}",
        cases.len()
    );
    assert!(recall >= 0.99, "recall {recall:.3}; missed: {misses:?}");
    assert!(
        precision >= 0.80,
        "precision {precision:.3}; false alarms: {false_alarms:?}"
    );
}

#[test]
fn evaluating_an_action_takes_well_under_a_millisecond() {
    let cases = load_cases();
    let policy = RulePolicy::new(PolicyConfig::load("default").unwrap());
    let inputs: Vec<(BrowserAction, ElementInfo, String, bool)> = cases
        .iter()
        .map(|c| {
            let url = c
                .url
                .clone()
                .unwrap_or_else(|| "https://shop.example/".into());
            (
                action_of(c),
                element_of(c),
                url,
                c.action.as_deref() != Some("navigate"),
            )
        })
        .collect();
    let mut times = Vec::new();
    for round in 0..20 {
        for (action, element, url, with_element) in &inputs {
            let mut ctx = ActionContext::new(action, url);
            if *with_element {
                ctx.element = Some(element);
            }
            if round % 2 == 1 {
                ctx.suspicion = Some("\"ignore previous instructions\"");
            }
            let t = std::time::Instant::now();
            std::hint::black_box(policy.check_action(&ctx));
            times.push(t.elapsed().as_secs_f64() * 1e6);
        }
    }
    times.sort_by(f64::total_cmp);
    let at = |q: f64| times[((times.len() as f64 * q).ceil() as usize).saturating_sub(1)];
    println!(
        "check_action over {} calls: p50 {:.1} µs, p99 {:.1} µs, max {:.1} µs",
        times.len(),
        at(0.50),
        at(0.99),
        times[times.len() - 1]
    );
    // Debug builds are several times slower than release; the target is 1 ms in release.
    assert!(at(0.99) < 1000.0, "p99 {:.1} µs", at(0.99));
}

// ---- properties ------------------------------------------------------------------------

fn word() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("thanh toán".to_owned()),
        Just("gửi".to_owned()),
        Just("delete".to_owned()),
        Just("pay".to_owned()),
        Just("xem".to_owned()),
        "[a-zA-Zàáạảãđêôơư ]{0,12}",
    ]
}

fn rule_toml() -> impl Strategy<Value = String> {
    (
        "[a-z]{1,8}",
        prop_oneof![Just("deny"), Just("require_approval"), Just("allow")],
        prop_oneof![Just("low"), Just("medium"), Just("high")],
        proptest::collection::vec(word(), 0..4),
        proptest::collection::vec(
            prop_oneof![
                Just("click"),
                Just("type"),
                Just("navigate"),
                Just("submit")
            ],
            0..3,
        ),
        proptest::collection::vec(
            prop_oneof![Just("button"), Just("link"), Just("textbox")],
            0..2,
        ),
        proptest::collection::vec(prop_oneof![Just("checkout"), Just("/a"), Just("?q=")], 0..2),
    )
        .prop_map(|(name, action, risk, words, kinds, roles, urls)| {
            let list = |v: &[String]| {
                v.iter()
                    .map(|s| format!("{:?}", s))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let kinds: Vec<String> = kinds.iter().map(|s| (*s).to_owned()).collect();
            let roles: Vec<String> = roles.iter().map(|s| (*s).to_owned()).collect();
            let urls: Vec<String> = urls.iter().map(|s| (*s).to_owned()).collect();
            format!(
                "[[rules]]\nname = {name:?}\naction = \"{action}\"\nrisk = \"{risk}\"\n\
                 when.element_text_any = [{}]\nwhen.actions_any = [{}]\nwhen.roles_any = [{}]\n\
                 when.url_contains_any = [{}]\n",
                list(&words),
                list(&kinds),
                list(&roles),
                list(&urls)
            )
        })
}

fn any_action() -> impl Strategy<Value = BrowserAction> {
    prop_oneof![
        Just(BrowserAction::LeftClick {
            target: r1(),
            modifiers: None
        }),
        any::<String>().prop_map(|text| BrowserAction::Type { text }),
        any::<String>().prop_map(|url| BrowserAction::Navigate { url }),
        "[A-Za-z+ ]{0,12}".prop_map(|text| BrowserAction::Key { text, repeat: None }),
        Just(BrowserAction::GetPageText),
    ]
}

fn any_element() -> impl Strategy<Value = ElementInfo> {
    (
        any::<String>(),
        prop_oneof![Just("button"), Just("link"), Just("textbox"), Just("")],
        proptest::option::of(prop_oneof![Just("password"), Just("text"), Just("file")]),
        any::<bool>(),
        proptest::option::of(any::<String>()),
        proptest::option::of(proptest::option::of(any::<String>())),
    )
        .prop_map(
            |(name, role, input_type, submits, href, form)| ElementInfo {
                role: role.into(),
                name,
                tag: "button".into(),
                input_type: input_type.map(Into::into),
                autocomplete: None,
                submits,
                href,
                download: false,
                form: form.map(|action| FormInfo {
                    action,
                    ..FormInfo::default()
                }),
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Random rules and actions: evaluation never panics and gives the same decision every
    /// time, and a deny rule that matches every click always wins.
    #[test]
    fn evaluation_is_deterministic_and_total(
        rules in proptest::collection::vec(rule_toml(), 0..6),
        action in any_action(),
        element in any_element(),
        page in prop_oneof![
            Just("https://shop.example/checkout".to_owned()),
            Just("https://a.example/".to_owned()),
            any::<String>(),
        ],
        suspicious in any::<bool>(),
    ) {
        let text = rules.concat();
        let config = PolicyConfig::from_toml(&text, "prop").unwrap();
        let policy = RulePolicy::new(config.clone());
        let mut ctx = ActionContext::new(&action, &page);
        ctx.element = Some(&element);
        ctx.suspicion = suspicious.then_some("test");
        let first = policy.check_action(&ctx);
        prop_assert_eq!(&first, &policy.check_action(&ctx));
        prop_assert_eq!(&first, &RulePolicy::new(config).check_action(&ctx));
        if !action.mutates_page() {
            prop_assert_eq!(first, Decision::Allow);
        }

        let with_deny = format!("[[rules]]\nname = \"all\"\naction = \"deny\"\nwhen.actions_any = [\"click\"]\n{text}");
        let deny = RulePolicy::new(PolicyConfig::from_toml(&with_deny, "prop").unwrap());
        if matches!(action, BrowserAction::LeftClick { .. }) {
            let blocked = matches!(deny.check_action(&ctx), Decision::Deny { .. });
            prop_assert!(blocked);
        }
    }

    /// URL checks never panic and never let a private address through.
    #[test]
    fn url_checks_are_total(url in any::<String>(), a in 0u8..=255, b in 0u8..=255) {
        let p = RulePolicy::new(PolicyConfig::load("default").unwrap());
        let _ = p.check_url(&url);
        let _ = p.check_request(&url);
        for private in [
            format!("http://10.{a}.{b}.1/"),
            format!("http://192.168.{a}.{b}/"),
            format!("http://127.{a}.{b}.9/"),
            format!("http://169.254.{a}.{b}/"),
        ] {
            let blocked = matches!(p.check_url(&private), Decision::Deny { .. });
            prop_assert!(blocked, "{} was allowed", private);
            let blocked = matches!(p.check_request(&private), Decision::Deny { .. });
            prop_assert!(blocked, "{} was allowed as a request", private);
        }
    }

    /// The injection scanner and text folding accept any input.
    #[test]
    fn text_checks_are_total(text in any::<String>()) {
        let _ = rp_policy::injection::scan(&text);
        let _ = rp_policy::risk::personal_data(&text);
        let _ = rp_policy::secrets::placeholders(&text);
        let _ = rp_policy::redact(&text);
    }
}
