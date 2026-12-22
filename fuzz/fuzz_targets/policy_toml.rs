//! Policy files: parsing never panics, and a policy that parses evaluates actions.
#![no_main]

use libfuzzer_sys::fuzz_target;
use rp_core::{ActionContext, BrowserAction, ElementInfo, Policy, Target};
use rp_policy::{PolicyConfig, RulePolicy};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(config) = PolicyConfig::from_toml(text, "fuzz") else {
        return;
    };
    let policy = RulePolicy::new(config);
    let click = BrowserAction::LeftClick {
        target: Target::Ref { reference: "ref_1".into() },
        modifiers: None,
    };
    let element = ElementInfo {
        role: "button".into(),
        name: "Thanh toán".into(),
        tag: "button".into(),
        ..ElementInfo::default()
    };
    let mut ctx = ActionContext::new(&click, "https://shop.example/checkout");
    ctx.element = Some(&element);
    let _ = policy.check_action(&ctx);
});
