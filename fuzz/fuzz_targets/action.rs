//! The risk classifier on arbitrary elements: fields come from the input split at NUL.
#![no_main]

use libfuzzer_sys::fuzz_target;
use rp_core::{ActionContext, BrowserAction, ElementInfo, FormInfo, Policy, Target};
use rp_policy::{PolicyConfig, RulePolicy, risk};
use std::sync::LazyLock;

static POLICY: LazyLock<Option<RulePolicy>> =
    LazyLock::new(|| PolicyConfig::load("default").ok().map(RulePolicy::new));

fuzz_target!(|data: &[u8]| {
    let Some((&kind, rest)) = data.split_first() else {
        return;
    };
    let text = String::from_utf8_lossy(rest);
    let mut f = text.split('\0').map(str::to_owned);
    let mut next = || f.next().unwrap_or_default();
    let (name, role, href, page, typed, form_action) = (next(), next(), next(), next(), next(), next());
    let target = Target::Ref { reference: "ref_1".into() };
    let action = match kind % 4 {
        0 => BrowserAction::LeftClick { target, modifiers: None },
        1 => BrowserAction::Type { text: typed },
        2 => BrowserAction::FormInput { target, value: serde_json::Value::String(typed) },
        _ => BrowserAction::Key { text: typed, repeat: None },
    };
    let element = ElementInfo {
        role,
        name,
        tag: "input".into(),
        input_type: (kind & 0x10 != 0).then(|| "password".into()),
        autocomplete: (kind & 0x20 != 0).then(|| "cc-number".into()),
        submits: kind & 0x40 != 0,
        href: (!href.is_empty()).then_some(href),
        download: kind & 0x80 != 0,
        form: (!form_action.is_empty()).then(|| FormInfo {
            action: Some(form_action),
            ..FormInfo::default()
        }),
    };
    let mut ctx = ActionContext::new(&action, &page);
    ctx.element = Some(&element);
    let _ = risk::signals(&ctx);
    if let Some(policy) = POLICY.as_ref() {
        let _ = policy.check_action(&ctx);
    }
});
