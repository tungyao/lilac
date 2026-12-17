//! Pure keyboard mapping helpers (keystroke -> engine key, shortcut detection).
//!
//! Kept free of GPUI runtime state so the mapping can be unit tested without a
//! window.

use gpui_kit::Modifiers;

/// Platform-independent subset of GPUI's modifiers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Mods {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub platform: bool,
}

impl Mods {
    pub(crate) fn from_gpui(modifiers: Modifiers) -> Self {
        Self {
            control: modifiers.control,
            alt: modifiers.alt,
            shift: modifiers.shift,
            platform: modifiers.platform,
        }
    }

    #[cfg(test)]
    pub(crate) const fn none() -> Self {
        Self {
            control: false,
            alt: false,
            shift: false,
            platform: false,
        }
    }
}

/// Application-level shortcuts that must not be sent to the remote shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shortcut {
    Copy,
    Paste,
    SelectAll,
    Search,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    /// Ctrl+Insert: copy if there is a selection, otherwise let the key through.
    CopyIfSelected,
}

/// Normalise a GPUI key name to the name the terminal core expects.
pub(crate) fn normalize_key(key: &str) -> String {
    let lowered = key.to_ascii_lowercase();
    match lowered.as_str() {
        " " | "spacebar" => "space".to_string(),
        "esc" => "escape".to_string(),
        "return" => "enter".to_string(),
        "del" => "delete".to_string(),
        "ins" => "insert".to_string(),
        "pgup" | "page_up" => "pageup".to_string(),
        "pgdown" | "pgdn" | "page_down" => "pagedown".to_string(),
        "equal" => "=".to_string(),
        "minus" => "-".to_string(),
        "plus" => "+".to_string(),
        _ => {
            if lowered.chars().count() == 1
                && lowered
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic())
            {
                lowered
            } else {
                // Keep symbols/case for single non-letter characters, lower-case named keys.
                if key.chars().count() == 1 {
                    key.to_string()
                } else {
                    lowered
                }
            }
        }
    }
}

/// A keystroke mapped into the fields `lilac_term::KeyInput` expects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MappedKey {
    pub key: String,
    pub text: Option<String>,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
    pub is_mac: bool,
}

/// Convert a GPUI keystroke's key/key_char/modifiers into a [`MappedKey`].
pub(crate) fn map_keystroke(
    raw_key: &str,
    key_char: Option<&str>,
    mods: Mods,
    is_mac: bool,
) -> MappedKey {
    let key = normalize_key(raw_key);
    let text = match key_char {
        Some(ch) if !ch.is_empty() => Some(ch.to_string()),
        _ => {
            if key == "space" {
                Some(" ".to_string())
            } else if key.chars().count() == 1 {
                let ch = key.chars().next().unwrap_or_default();
                if mods.shift && ch.is_ascii_alphabetic() {
                    Some(ch.to_ascii_uppercase().to_string())
                } else {
                    Some(ch.to_string())
                }
            } else {
                None
            }
        }
    };
    MappedKey {
        key,
        text,
        ctrl: mods.control,
        alt: mods.alt,
        shift: mods.shift,
        meta: mods.platform,
        is_mac,
    }
}

/// Classify a keystroke as one of our application shortcuts.
///
/// * macOS: ⌘C/⌘V/⌘A/⌘F and ⌘+ / ⌘- / ⌘0.
/// * Windows/Linux: Ctrl+Shift+C/V/A/F, Shift+Insert (paste), Ctrl+Insert
///   (copy if selected), Ctrl+= / Ctrl+- / Ctrl+0 (font size).
///
/// Plain Ctrl+C is intentionally *not* a shortcut so it reaches the shell as ^C.
pub(crate) fn shortcut_for(raw_key: &str, mods: Mods, is_mac: bool) -> Option<Shortcut> {
    let key = normalize_key(raw_key);
    if is_mac {
        if !mods.platform || mods.control || mods.alt {
            return None;
        }
        return match key.as_str() {
            "c" if !mods.shift => Some(Shortcut::Copy),
            "v" if !mods.shift => Some(Shortcut::Paste),
            "a" if !mods.shift => Some(Shortcut::SelectAll),
            "f" if !mods.shift => Some(Shortcut::Search),
            "=" | "+" => Some(Shortcut::ZoomIn),
            "-" | "_" => Some(Shortcut::ZoomOut),
            "0" if !mods.shift => Some(Shortcut::ZoomReset),
            _ => None,
        };
    }

    if mods.platform || mods.alt {
        return None;
    }
    if mods.control && mods.shift {
        return match key.as_str() {
            "c" | "insert" => Some(Shortcut::Copy),
            "v" => Some(Shortcut::Paste),
            "a" => Some(Shortcut::SelectAll),
            "f" => Some(Shortcut::Search),
            "=" | "+" => Some(Shortcut::ZoomIn),
            "-" | "_" => Some(Shortcut::ZoomOut),
            "0" => Some(Shortcut::ZoomReset),
            _ => None,
        };
    }
    if mods.shift && !mods.control && key == "insert" {
        return Some(Shortcut::Paste);
    }
    if mods.control && !mods.shift {
        return match key.as_str() {
            "insert" => Some(Shortcut::CopyIfSelected),
            "=" | "+" => Some(Shortcut::ZoomIn),
            "-" | "_" => Some(Shortcut::ZoomOut),
            "0" => Some(Shortcut::ZoomReset),
            _ => None,
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mods(control: bool, alt: bool, shift: bool, platform: bool) -> Mods {
        Mods {
            control,
            alt,
            shift,
            platform,
        }
    }

    #[test]
    fn normalizes_key_names() {
        assert_eq!(normalize_key(" "), "space");
        assert_eq!(normalize_key("space"), "space");
        assert_eq!(normalize_key("esc"), "escape");
        assert_eq!(normalize_key("Return"), "enter");
        assert_eq!(normalize_key("pageup"), "pageup");
        assert_eq!(normalize_key("page_down"), "pagedown");
        assert_eq!(normalize_key("A"), "a");
        assert_eq!(normalize_key("1"), "1");
        assert_eq!(normalize_key("!"), "!");
        assert_eq!(normalize_key("f5"), "f5");
        assert_eq!(normalize_key("equal"), "=");
    }

    #[test]
    fn maps_named_and_character_keys() {
        let plain = map_keystroke("enter", None, Mods::none(), false);
        assert_eq!(plain.key, "enter");
        assert_eq!(plain.text, None);
        assert!(!plain.ctrl && !plain.alt && !plain.shift && !plain.meta);

        let space = map_keystroke("space", Some(" "), Mods::none(), false);
        assert_eq!(space.key, "space");
        assert_eq!(space.text.as_deref(), Some(" "));

        let shifted = map_keystroke("1", Some("!"), mods(false, false, true, false), false);
        assert_eq!(shifted.key, "1");
        assert_eq!(shifted.text.as_deref(), Some("!"));
        assert!(shifted.shift);

        let ctrl_c = map_keystroke("c", Some("c"), mods(true, false, false, false), false);
        assert_eq!(ctrl_c.key, "c");
        assert_eq!(ctrl_c.text.as_deref(), Some("c"));
        assert!(ctrl_c.ctrl);

        let alt_x = map_keystroke("x", Some("x"), mods(false, true, false, false), false);
        assert!(alt_x.alt);

        let cmd = map_keystroke("k", None, mods(false, false, false, true), true);
        assert!(cmd.meta);
        assert!(cmd.is_mac);

        let arrow = map_keystroke("up", None, mods(false, false, false, false), false);
        assert_eq!(arrow.key, "up");
        assert_eq!(arrow.text, None);

        let f12 = map_keystroke("f12", None, Mods::none(), false);
        assert_eq!(f12.key, "f12");

        // Shifted letters without key_char fall back to uppercase text.
        let upper = map_keystroke("a", None, mods(false, false, true, false), false);
        assert_eq!(upper.key, "a");
        assert_eq!(upper.text.as_deref(), Some("A"));
    }

    #[test]
    fn plain_ctrl_c_is_not_a_shortcut() {
        assert_eq!(
            shortcut_for("c", mods(true, false, false, false), false),
            None
        );
        assert_eq!(
            shortcut_for("c", mods(true, false, false, false), true),
            None
        );
    }

    #[test]
    fn windows_linux_shortcuts() {
        let cs = mods(true, false, true, false);
        assert_eq!(shortcut_for("c", cs, false), Some(Shortcut::Copy));
        assert_eq!(shortcut_for("C", cs, false), Some(Shortcut::Copy));
        assert_eq!(shortcut_for("v", cs, false), Some(Shortcut::Paste));
        assert_eq!(shortcut_for("a", cs, false), Some(Shortcut::SelectAll));
        assert_eq!(shortcut_for("f", cs, false), Some(Shortcut::Search));
        assert_eq!(
            shortcut_for("insert", mods(false, false, true, false), false),
            Some(Shortcut::Paste)
        );
        assert_eq!(
            shortcut_for("insert", mods(true, false, false, false), false),
            Some(Shortcut::CopyIfSelected)
        );
        assert_eq!(
            shortcut_for("=", mods(true, false, false, false), false),
            Some(Shortcut::ZoomIn)
        );
        assert_eq!(
            shortcut_for("minus", mods(true, false, false, false), false),
            Some(Shortcut::ZoomOut)
        );
        assert_eq!(
            shortcut_for("0", mods(true, false, false, false), false),
            Some(Shortcut::ZoomReset)
        );
        // Ctrl+Shift+C must not be caught on macOS.
        assert_eq!(shortcut_for("c", cs, true), None);
        // Alt combinations are never app shortcuts on Windows/Linux.
        assert_eq!(
            shortcut_for("c", mods(true, true, true, false), false),
            None
        );
    }

    #[test]
    fn mac_shortcuts() {
        let cmd = mods(false, false, false, true);
        assert_eq!(shortcut_for("c", cmd, true), Some(Shortcut::Copy));
        assert_eq!(shortcut_for("v", cmd, true), Some(Shortcut::Paste));
        assert_eq!(shortcut_for("a", cmd, true), Some(Shortcut::SelectAll));
        assert_eq!(shortcut_for("f", cmd, true), Some(Shortcut::Search));
        assert_eq!(shortcut_for("=", cmd, true), Some(Shortcut::ZoomIn));
        assert_eq!(
            shortcut_for("=", mods(false, false, true, true), true),
            Some(Shortcut::ZoomIn)
        );
        assert_eq!(shortcut_for("-", cmd, true), Some(Shortcut::ZoomOut));
        assert_eq!(shortcut_for("0", cmd, true), Some(Shortcut::ZoomReset));
        // Ctrl+Shift+C is a shell key on macOS.
        assert_eq!(
            shortcut_for("c", mods(true, false, true, false), true),
            None
        );
    }

    #[test]
    fn tab_is_not_an_app_shortcut_and_maps_to_tab_key() {
        let plain = mods(false, false, false, false);
        assert_eq!(shortcut_for("tab", plain, false), None);
        assert_eq!(
            shortcut_for("tab", mods(false, false, true, false), false),
            None
        );
        let mapped = map_keystroke("tab", None, plain, false);
        assert_eq!(mapped.key, "tab");
        assert_eq!(mapped.text, None);
        let back = map_keystroke("tab", None, mods(false, false, true, false), false);
        assert_eq!(back.key, "tab");
        assert!(back.shift);
    }

    #[test]
    fn mods_from_gpui() {
        let gpui = Modifiers {
            control: true,
            alt: false,
            shift: true,
            platform: false,
            function: false,
        };
        assert_eq!(Mods::from_gpui(gpui), mods(true, false, true, false));
    }
}
