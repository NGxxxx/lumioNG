//! Shortcut combos (`"Mod+Shift+F9"`): matching a key press and display text. Port of the pure
//! parts of `shortcuts.ts`. The webview-only guards (`isDefaultWebviewAccelerator`,
//! `blocksNativeSelectAll`, `isTypingTarget`) are not ported: a Slint window has no browser
//! accelerators, and "typing target" is the focused widget, known to the UI layer.

/// Cmd on macOS, Ctrl everywhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Mac,
    Other,
}

/// A key press as the UI saw it (the fields of a DOM `KeyboardEvent` the matcher reads).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyPress {
    /// The produced key name (`"s"`, `"F9"`, `"ArrowDown"`, `"å"`…); empty when unknown.
    pub key: String,
    /// The physical key (`"KeyA"`, `"Digit1"`), when known.
    pub code: Option<String>,
    pub ctrl: bool,
    pub meta: bool,
    pub shift: bool,
    pub alt: bool,
}

struct ParsedCombo {
    key: String,
    ctrl: bool,
    meta: bool,
    shift: bool,
    alt: bool,
}

fn parse_combo(combo: &str, platform: Platform) -> ParsedCombo {
    let parts: Vec<&str> = combo.split('+').collect();
    let (key, mods) = parts.split_last().expect("split yields at least one part");
    let has = |m: &str| mods.contains(&m);
    let mac = platform == Platform::Mac;
    ParsedCombo {
        key: key.to_lowercase(),
        ctrl: if has("Mod") { !mac } else { has("Ctrl") },
        meta: if has("Mod") { mac } else { has("Meta") },
        shift: has("Shift"),
        alt: has("Alt"),
    }
}

/// Physical letter/digit of a `KeyA` / `Digit1` code.
fn physical_key(code: &str) -> Option<String> {
    if let Some(l) = code.strip_prefix("Key").filter(|l| l.len() == 1 && l.as_bytes()[0].is_ascii_uppercase()) {
        return Some(l.to_lowercase());
    }
    code.strip_prefix("Digit").filter(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_digit()).map(String::from)
}

/// Does this key press match a combo like `"Mod+Shift+F9"`? `Mod` resolves per platform. With Alt
/// held (mac Option / AltGr turn letters into other characters), letters and digits also match by
/// physical key.
pub fn matches_event(combo: &str, e: &KeyPress, platform: Platform) -> bool {
    if e.key.is_empty() {
        return false;
    }
    let p = parse_combo(combo, platform);
    let physical = if e.alt { e.code.as_deref().and_then(physical_key) } else { None };
    if e.key.to_lowercase() != p.key && physical.as_deref() != Some(p.key.as_str()) {
        return false;
    }
    e.ctrl == p.ctrl && e.meta == p.meta && e.shift == p.shift && e.alt == p.alt
}

fn display_key(lower: &str) -> Option<&'static str> {
    Some(match lower {
        "delete" => "Del",
        "insert" => "Ins",
        "escape" => "Esc",
        "enter" => "Enter",
        "tab" => "Tab",
        "arrowup" => "↑",
        "arrowdown" => "↓",
        "arrowleft" => "←",
        "arrowright" => "→",
        _ => return None,
    })
}

/// Display string for a combo: `"Mod+S"` → `"Ctrl+S"` (Windows/Linux) or `"⌘S"` (mac).
pub fn format_combo(combo: &str, platform: Platform) -> String {
    let mac = platform == Platform::Mac;
    let parts: Vec<&str> = combo.split('+').collect();
    let (key, mods) = parts.split_last().expect("split yields at least one part");
    let mut out: Vec<String> = mods
        .iter()
        .map(|m| {
            match (*m, mac) {
                ("Mod", true) | ("Meta", true) => "⌘",
                ("Mod", false) => "Ctrl",
                ("Shift", true) => "⇧",
                ("Alt", true) => "⌥",
                ("Meta", false) => "Win",
                (other, _) => other,
            }
            .to_string()
        })
        .collect();
    let dk = display_key(&key.to_lowercase())
        .map(String::from)
        .unwrap_or_else(|| if key.chars().count() == 1 { key.to_uppercase() } else { (*key).to_string() });
    out.push(dk);
    out.join(if mac { "" } else { "+" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(key: &str) -> KeyPress {
        KeyPress { key: key.into(), ..KeyPress::default() }
    }
    fn ctrl(key: &str) -> KeyPress {
        KeyPress { ctrl: true, ..ev(key) }
    }
    const OTHER: Platform = Platform::Other;
    const MAC: Platform = Platform::Mac;

    #[test]
    fn mod_s_is_ctrl_s_on_other() {
        assert!(matches_event("Mod+S", &ctrl("s"), OTHER));
    }

    #[test]
    fn mod_s_is_cmd_s_on_mac() {
        assert!(!matches_event("Mod+S", &ctrl("s"), MAC));
        assert!(matches_event("Mod+S", &KeyPress { meta: true, ..ev("s") }, MAC));
    }

    #[test]
    fn rejects_extra_modifier() {
        assert!(!matches_event("Mod+S", &KeyPress { shift: true, ..ctrl("s") }, OTHER));
    }

    #[test]
    fn bare_function_key() {
        assert!(matches_event("F9", &ev("F9"), OTHER));
        assert!(!matches_event("F9", &ctrl("F9"), OTHER));
    }

    #[test]
    fn multi_modifier_combo() {
        assert!(matches_event("Mod+Shift+F9", &KeyPress { shift: true, ..ctrl("F9") }, OTHER));
    }

    #[test]
    fn key_is_case_insensitive() {
        assert!(matches_event("Mod+S", &ctrl("S"), OTHER));
    }

    #[test]
    fn no_key_never_matches() {
        assert!(!matches_event("Mod+S", &ctrl(""), OTHER));
    }

    #[test]
    fn named_keys() {
        assert!(matches_event("Insert", &ev("Insert"), OTHER));
        assert!(matches_event("Mod+Delete", &ctrl("Delete"), OTHER));
        assert!(matches_event("Escape", &ev("Escape"), OTHER));
    }

    #[test]
    fn formats() {
        assert_eq!(format_combo("Mod+S", OTHER), "Ctrl+S");
        assert_eq!(format_combo("Mod+S", MAC), "⌘S");
        assert_eq!(format_combo("F9", OTHER), "F9");
        assert_eq!(format_combo("Mod+Insert", OTHER), "Ctrl+Ins");
        assert_eq!(format_combo("Escape", OTHER), "Esc");
        assert_eq!(format_combo("Mod+Delete", OTHER), "Ctrl+Del");
        assert_eq!(format_combo("Mod+Shift+F9", OTHER), "Ctrl+Shift+F9");
        assert_eq!(format_combo("Mod+Alt+A", MAC), "⌘⌥A");
        assert_eq!(format_combo("Mod+Shift+Tab", MAC), "⌘⇧Tab");
    }

    #[test]
    fn alt_modified_characters_match_by_physical_key() {
        let a = |key: &str, ctrl: bool, meta: bool| KeyPress { key: key.into(), code: Some("KeyA".into()), ctrl, meta, alt: true, shift: false };
        assert!(matches_event("Mod+Alt+A", &a("å", false, true), MAC));
        assert!(matches_event("Mod+Alt+A", &a("ą", true, false), OTHER));
        assert!(!matches_event("Mod+Alt+A", &a("å", false, false), OTHER));
    }
}
