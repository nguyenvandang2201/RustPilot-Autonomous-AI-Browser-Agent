//! URL normalization and the navigation checks: never panic, and an internal address
//! never passes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use rp_core::{ActionContext, BrowserAction, Decision, Policy};
use rp_policy::{PolicyConfig, RulePolicy, net, risk};
use std::sync::LazyLock;

static POLICY: LazyLock<Option<RulePolicy>> =
    LazyLock::new(|| PolicyConfig::load("default").ok().map(RulePolicy::new));

fuzz_target!(|data: &[u8]| {
    let Ok(url) = std::str::from_utf8(data) else {
        return;
    };
    let normalized = net::normalize(url);
    let _ = risk::url_words(url);
    let _ = risk::looks_like_file(url);
    let _ = risk::looks_like_program(url);
    let Some(policy) = POLICY.as_ref() else {
        return;
    };
    let action = BrowserAction::Navigate { url: url.to_owned() };
    let decision = policy.check_action(&ActionContext::new(&action, "https://example.com/"));
    // A URL whose host is an internal address must never be allowed.
    if let Ok(Some(u)) = normalized
        && let Some(host) = u.host()
        && net::host_is_internal(&host)
    {
        assert!(!matches!(decision, Decision::Allow), "{url} was allowed");
    }
});
