//! The checks that run on page text and typed text: injection scan, redaction, personal
//! data and card numbers.
#![no_main]

use libfuzzer_sys::fuzz_target;
use rp_policy::{injection, redact, risk};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let findings = injection::scan(&text);
    let _ = injection::describe(&findings);
    let redacted = redact(&text);
    // Redacting is idempotent.
    assert_eq!(redact(&redacted), redacted);
    let _ = risk::personal_data(&text);
    let _ = risk::card_number(&text);
});
