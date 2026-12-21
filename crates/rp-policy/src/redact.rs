//! Masks credentials before text reaches logs or traces.

const MASK: &str = "[REDACTED]";

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '+' | '/' | '=')
}

/// Replaces the token that follows each occurrence of `marker` (case-insensitive).
fn mask_after(text: &str, marker: &str, keep_marker: bool) -> String {
    let lower = text.to_ascii_lowercase();
    let marker_lower = marker.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while let Some(pos) = lower[i..].find(&marker_lower) {
        let start = i + pos;
        let after = start + marker.len();
        out.push_str(&text[i..start]);
        if keep_marker {
            out.push_str(&text[start..after]);
        }
        let token_len = text[after..]
            .chars()
            .take_while(|c| token_char(*c))
            .map(char::len_utf8)
            .sum::<usize>();
        if token_len == 0 && keep_marker {
            i = after;
            continue;
        }
        out.push_str(MASK);
        i = after + token_len;
    }
    out.push_str(&text[i..]);
    out
}

/// Masks Anthropic API keys, bearer tokens and `x-api-key` / `authorization` values.
#[must_use]
pub fn redact(text: &str) -> String {
    let mut s = mask_after(text, "sk-ant-", false);
    for marker in [
        "bearer ",
        "x-api-key: ",
        "\"x-api-key\":\"",
        "authorization: ",
        "\"authorization\":\"",
        "api_key=",
    ] {
        s = mask_after(&s, marker, true);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_known_secrets() {
        assert_eq!(redact("key sk-ant-api03-AbC_123 end"), "key [REDACTED] end");
        assert_eq!(
            redact("Authorization: Bearer abc.def-ghi"),
            "Authorization: [REDACTED] [REDACTED]"
        );
        assert_eq!(
            redact("token: Bearer abc.def-ghi"),
            "token: Bearer [REDACTED]"
        );
        assert_eq!(
            redact(r#"{"x-api-key":"secret123"}"#),
            r#"{"x-api-key":"[REDACTED]"}"#
        );
        assert_eq!(redact("nothing to hide: bearer"), "nothing to hide: bearer");
        assert_eq!(
            redact("Xin chào sk-ant-x và tiếng Việt"),
            "Xin chào [REDACTED] và tiếng Việt"
        );
    }
}
