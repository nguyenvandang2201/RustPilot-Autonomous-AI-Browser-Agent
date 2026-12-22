//! Keyboard syntax of the toolset (`"Enter"`, `"ctrl+a"`, `"Backspace Backspace"`).

pub const ALT: i64 = 1;
pub const CTRL: i64 = 2;
pub const META: i64 = 4;
pub const SHIFT: i64 = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub key: String,
    pub code: String,
    pub key_code: i64,
    /// Text the key produces (none for control keys or with ctrl/meta held).
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chord {
    pub modifiers: i64,
    pub key: Key,
    /// Editing commands Chrome needs for shortcuts in headless mode.
    pub commands: Vec<String>,
}

fn named(name: &str) -> Option<Key> {
    let k = |key: &str, code: &str, kc: i64, text: Option<&str>| Key {
        key: key.to_owned(),
        code: code.to_owned(),
        key_code: kc,
        text: text.map(str::to_owned),
    };
    let lower = name.to_ascii_lowercase();
    Some(match lower.as_str() {
        "enter" | "return" | "kp_enter" => k("Enter", "Enter", 13, Some("\r")),
        "tab" => k("Tab", "Tab", 9, None),
        "escape" | "esc" => k("Escape", "Escape", 27, None),
        "backspace" => k("Backspace", "Backspace", 8, None),
        "delete" | "del" => k("Delete", "Delete", 46, None),
        "space" | " " => k(" ", "Space", 32, Some(" ")),
        "arrowup" | "up" => k("ArrowUp", "ArrowUp", 38, None),
        "arrowdown" | "down" => k("ArrowDown", "ArrowDown", 40, None),
        "arrowleft" | "left" => k("ArrowLeft", "ArrowLeft", 37, None),
        "arrowright" | "right" => k("ArrowRight", "ArrowRight", 39, None),
        "home" => k("Home", "Home", 36, None),
        "end" => k("End", "End", 35, None),
        "pageup" | "page_up" | "prior" => k("PageUp", "PageUp", 33, None),
        "pagedown" | "page_down" | "next" => k("PageDown", "PageDown", 34, None),
        "insert" => k("Insert", "Insert", 45, None),
        f if f.len() >= 2
            && f.starts_with('f')
            && f[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) =>
        {
            let n: i64 = f[1..].parse().unwrap_or(1);
            let upper = format!("F{n}");
            k(&upper, &upper, 111 + n, None)
        }
        _ => return None,
    })
}

fn character(c: char) -> Key {
    let upper = c.to_ascii_uppercase();
    let (code, key_code) = if c.is_ascii_alphabetic() {
        (format!("Key{upper}"), upper as i64)
    } else if c.is_ascii_digit() {
        (format!("Digit{c}"), c as i64)
    } else {
        (String::new(), 0)
    };
    Key {
        key: c.to_string(),
        code,
        key_code,
        text: Some(c.to_string()),
    }
}

/// The key for a `KeyboardEvent.key` value from the live view. Characters produce no text
/// while Ctrl or Meta is held (shortcuts).
pub fn key_for(key: &str, modifiers: i64) -> Key {
    let mut chars = key.chars();
    let mut k = match (chars.next(), chars.next()) {
        (Some(c), None) => character(c),
        _ => named(key).unwrap_or_else(|| Key {
            key: key.to_owned(),
            code: String::new(),
            key_code: 0,
            text: None,
        }),
    };
    if modifiers & (CTRL | META) != 0 {
        k.text = None;
    }
    k
}

fn modifier(name: &str) -> Option<i64> {
    match name.to_ascii_lowercase().as_str() {
        "ctrl" | "control" | "control_l" | "control_r" => Some(CTRL),
        "shift" | "shift_l" | "shift_r" => Some(SHIFT),
        "alt" | "option" | "alt_l" | "alt_r" => Some(ALT),
        "meta" | "cmd" | "command" | "super" | "win" | "super_l" => Some(META),
        _ => None,
    }
}

/// Parses one chord such as `ctrl+shift+t` or `Enter`.
pub fn parse_chord(text: &str) -> Result<Chord, String> {
    let parts: Vec<&str> = text.split('+').filter(|p| !p.is_empty()).collect();
    let Some((last, mods)) = parts.split_last() else {
        return Err(format!("empty key {text:?}"));
    };
    let mut modifiers = 0;
    for m in mods {
        modifiers |= modifier(m).ok_or_else(|| format!("unknown modifier {m:?} in {text:?}"))?;
    }
    let mut key = if let Some(k) = named(last) {
        k
    } else if let Some(m) = modifier(last) {
        // A lone modifier, e.g. "shift".
        let name = match m {
            CTRL => "Control",
            SHIFT => "Shift",
            ALT => "Alt",
            _ => "Meta",
        };
        Key {
            key: name.to_owned(),
            code: format!("{name}Left"),
            key_code: [16, 17, 18, 91][[SHIFT, CTRL, ALT, META]
                .iter()
                .position(|x| *x == m)
                .unwrap_or(0)],
            text: None,
        }
    } else {
        let mut chars = last.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => character(c),
            _ => return Err(format!("unknown key {last:?}")),
        }
    };
    if modifiers & (CTRL | META | ALT) != 0 {
        key.text = None;
    } else if modifiers & SHIFT != 0
        && let Some(upper) = key.text.as_ref().map(|t| t.to_uppercase())
    {
        key.text = Some(upper.clone());
        key.key = upper;
    }
    let mut commands = Vec::new();
    if modifiers & (CTRL | META) != 0 {
        let cmd = match key.key.to_ascii_lowercase().as_str() {
            "a" => Some("selectAll"),
            "c" => Some("copy"),
            "v" => Some("paste"),
            "x" => Some("cut"),
            "z" => Some(if modifiers & SHIFT != 0 {
                "redo"
            } else {
                "undo"
            }),
            "y" => Some("redo"),
            _ => None,
        };
        commands.extend(cmd.map(str::to_owned));
    }
    Ok(Chord {
        modifiers,
        key,
        commands,
    })
}

/// Parses a space-separated sequence of chords.
pub fn parse_sequence(text: &str) -> Result<Vec<Chord>, String> {
    if text == " " {
        return Ok(vec![parse_chord("space")?]);
    }
    text.split_whitespace().map(parse_chord).collect()
}

/// Parses the `modifiers` of a click (`"shift"`, `"ctrl+shift"`).
pub fn parse_modifiers(text: Option<&str>) -> Result<i64, String> {
    let Some(text) = text else { return Ok(0) };
    text.split('+')
        .filter(|p| !p.trim().is_empty())
        .map(|m| modifier(m.trim()).ok_or_else(|| format!("unknown modifier {m:?}")))
        .try_fold(0, |acc, m| m.map(|m| acc | m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_keys_chords_and_sequences() {
        let c = parse_chord("Enter").unwrap();
        assert_eq!(
            (c.key.key.as_str(), c.key.key_code, c.key.text.as_deref()),
            ("Enter", 13, Some("\r"))
        );
        let c = parse_chord("ctrl+a").unwrap();
        assert_eq!(c.modifiers, CTRL);
        assert_eq!(c.key.text, None);
        assert_eq!(c.commands, vec!["selectAll"]);
        let c = parse_chord("shift+a").unwrap();
        assert_eq!(c.key.text.as_deref(), Some("A"));
        assert_eq!(parse_sequence("Backspace Backspace").unwrap().len(), 2);
        assert_eq!(parse_chord("F5").unwrap().key.key_code, 116);
        assert_eq!(parse_chord("Page_Down").unwrap().key.key, "PageDown");
        assert!(parse_chord("ctrl+").is_ok());
        assert!(parse_chord("hyper+x").is_err());
        assert!(parse_chord("NotAKey").is_err());
        assert_eq!(parse_modifiers(Some("ctrl+shift")).unwrap(), CTRL | SHIFT);
        assert_eq!(parse_sequence(" ").unwrap()[0].key.code, "Space");
    }
}
