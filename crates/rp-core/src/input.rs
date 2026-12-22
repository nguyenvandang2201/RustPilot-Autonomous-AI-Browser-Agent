//! Mouse and keyboard input from a user who took control of the browser (takeover mode).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerButton {
    #[default]
    Left,
    Middle,
    Right,
}

/// Modifier keys held, as in the DevTools protocol: Alt 1, Ctrl 2, Meta 4, Shift 8.
pub type Modifiers = u8;

/// One input event. Positions are fractions (0..1) of the live view's width and height, so
/// the viewer does not need to know the page's size.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UserInput {
    MouseMove {
        x: f64,
        y: f64,
        #[serde(default)]
        modifiers: Modifiers,
    },
    MouseDown {
        x: f64,
        y: f64,
        #[serde(default)]
        button: PointerButton,
        #[serde(default = "one")]
        click_count: u8,
        #[serde(default)]
        modifiers: Modifiers,
    },
    MouseUp {
        x: f64,
        y: f64,
        #[serde(default)]
        button: PointerButton,
        #[serde(default = "one")]
        click_count: u8,
        #[serde(default)]
        modifiers: Modifiers,
    },
    Wheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    },
    /// `key` is `KeyboardEvent.key` (`"a"`, `"Enter"`, `"ArrowLeft"`).
    KeyDown {
        key: String,
        #[serde(default)]
        code: String,
        #[serde(default)]
        modifiers: Modifiers,
    },
    KeyUp {
        key: String,
        #[serde(default)]
        code: String,
        #[serde(default)]
        modifiers: Modifiers,
    },
    /// Text to insert as typed (paste, IME).
    Text { text: String },
}

fn one() -> u8 {
    1
}

impl UserInput {
    /// Whether the event is well formed: positions inside 0..1, short text.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let inside = |x: f64, y: f64| (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y);
        match self {
            Self::MouseMove { x, y, .. }
            | Self::MouseDown { x, y, .. }
            | Self::MouseUp { x, y, .. } => inside(*x, *y),
            Self::Wheel {
                x,
                y,
                delta_x,
                delta_y,
            } => inside(*x, *y) && delta_x.abs() <= 10_000.0 && delta_y.abs() <= 10_000.0,
            Self::KeyDown { key, code, .. } | Self::KeyUp { key, code, .. } => {
                !key.is_empty() && key.len() <= 32 && code.len() <= 32
            }
            Self::Text { text } => text.chars().count() <= 2000,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_round_trips_and_is_checked() {
        let e: UserInput =
            serde_json::from_str(r#"{"kind":"mouse_down","x":0.5,"y":0.25}"#).unwrap();
        assert_eq!(
            e,
            UserInput::MouseDown {
                x: 0.5,
                y: 0.25,
                button: PointerButton::Left,
                click_count: 1,
                modifiers: 0
            }
        );
        assert!(e.is_valid());
        assert!(
            !UserInput::MouseMove {
                x: 1.5,
                y: 0.0,
                modifiers: 0
            }
            .is_valid()
        );
        assert!(
            !UserInput::KeyDown {
                key: String::new(),
                code: String::new(),
                modifiers: 0
            }
            .is_valid()
        );
    }
}
