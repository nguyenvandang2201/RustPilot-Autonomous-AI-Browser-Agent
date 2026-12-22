# Fuzz targets

Fuzzing for the policy engine (Phase 4): URL parsing and navigation checks, the text
checks that run on page content, policy files, and the risk classifier. It needs
[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) and a nightly toolchain, so it is a
separate workspace that the main build and CI skip.

```sh
cargo install cargo-fuzz
cd fuzz
cargo +nightly fuzz run url_policy -- -max_total_time=300
cargo +nightly fuzz run page_text  -- -max_total_time=300
cargo +nightly fuzz run policy_toml -- -max_total_time=300
cargo +nightly fuzz run action     -- -max_total_time=300
```

| Target | Checks |
|---|---|
| `url_policy` | `net::normalize`, URL words, the navigation decision; an internal host is never allowed |
| `page_text` | injection scan, redaction (idempotent), personal data and card numbers |
| `policy_toml` | parsing a policy file; a policy that parses can evaluate an action |
| `action` | the risk signals and the decision for arbitrary elements and typed text |

Crashes land in `fuzz/artifacts/<target>/`; add the input to a unit test when fixing one.
The stable-toolchain property tests in `crates/rp-policy/tests/policy.rs` cover the same
functions with random inputs on every test run.
