//! Text normalization shared by `find` and the policy keyword matcher.

use unicode_normalization::UnicodeNormalization;

/// Lower-case, strips Vietnamese and other diacritics (`Thanh toán` → `thanh toan`,
/// `Đặt` → `dat`) and collapses whitespace.
#[must_use]
pub fn fold(text: &str) -> String {
    let stripped: String = text
        .nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .map(|c| match c {
            'đ' | 'Đ' => 'd',
            other => other,
        })
        .flat_map(char::to_lowercase)
        .collect();
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Splits folded text into alphanumeric words.
#[must_use]
pub fn words(text: &str) -> Vec<String> {
    fold(text)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Collapses whitespace and cuts to `max` characters, adding `…` when cut.
#[must_use]
pub fn clip(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let mut out: String = flat.chars().take(max).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_vietnamese() {
        assert_eq!(fold("  Thanh  TOÁN ngay "), "thanh toan ngay");
        assert_eq!(fold("Đặt hàng"), "dat hang");
        assert_eq!(fold("Xoá"), fold("Xóa"));
        // NFD input folds the same as NFC input.
        assert_eq!(
            fold("Tie\u{0302}\u{0301}ng Vie\u{0323}\u{0302}t"),
            fold("Tiếng Việt")
        );
    }

    #[test]
    fn splits_words_and_clips() {
        assert_eq!(words("Gửi đơn-hàng!"), vec!["gui", "don", "hang"]);
        assert_eq!(clip("a  b\nc", 10), "a b c");
        assert_eq!(clip("abcdef", 3), "abc…");
    }
}
