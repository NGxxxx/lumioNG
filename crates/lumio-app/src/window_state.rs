//! Window size / position / maximized, kept across runs in prefs.json (key `window-state`, JSON).
//! The first run after 0.6.0 reads the Tauri window-state plugin's `.window-state.json` once.
//!
//! ASSUMPTION (not verified against the plugin source, which is not on this machine):
//! `tauri-plugin-window-state` v2 writes `{ "<label>": { "width", "height", "x", "y", "prev_x",
//! "prev_y", "maximized", "visible", "decorated", "fullscreen" } }` with PHYSICAL pixels, and the
//! 0.6.0 window label was "main". Unknown or missing fields are ignored; an unreadable file is
//! simply skipped (the window opens at its default size).

use serde::{Deserialize, Serialize};

/// prefs.json key (new: 0.6.0 kept this in the plugin's own file).
pub const PREF_KEY: &str = "window-state";
/// The Tauri plugin's file in the config dir.
pub const TAURI_FILE: &str = ".window-state.json";

/// Smallest size worth restoring (a collapsed or bogus saved size would leave an unusable window).
const MIN_WIDTH: u32 = 400;
const MIN_HEIGHT: u32 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WindowState {
    /// Physical pixels of the normal (not maximized) window.
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    pub maximized: bool,
}

impl WindowState {
    /// Size worth restoring.
    pub fn usable(&self) -> bool {
        self.width >= MIN_WIDTH && self.height >= MIN_HEIGHT
    }
}

/// Our own saved value.
pub fn parse_pref(text: &str) -> Option<WindowState> {
    serde_json::from_str::<WindowState>(text).ok().filter(WindowState::usable)
}

/// The 0.6.0 plugin file (`main` window; else the only window in it).
pub fn parse_tauri(text: &str) -> Option<WindowState> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let obj = v.as_object()?;
    let w = obj.get("main").or_else(|| if obj.len() == 1 { obj.values().next() } else { None })?;
    let num = |k: &str| w.get(k).and_then(serde_json::Value::as_i64);
    let s = WindowState {
        width: u32::try_from(num("width")?).ok()?,
        height: u32::try_from(num("height")?).ok()?,
        x: i32::try_from(num("x").unwrap_or(0)).unwrap_or(0),
        y: i32::try_from(num("y").unwrap_or(0)).unwrap_or(0),
        maximized: w.get("maximized").and_then(serde_json::Value::as_bool).unwrap_or(false),
    };
    s.usable().then_some(s)
}

/// What to save at exit: a maximized window keeps the normal size it had before (`previous`), so
/// un-maximizing next time restores a sensible size.
pub fn to_save(now: WindowState, previous: Option<WindowState>) -> WindowState {
    if now.maximized {
        if let Some(p) = previous.filter(WindowState::usable) {
            return WindowState { maximized: true, ..p };
        }
    }
    now
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_tauri_plugin_file() {
        let t = r#"{"main":{"width":1400,"height":900,"x":40,"y":30,"prev_x":0,"prev_y":0,"maximized":true,"visible":true,"decorated":false,"fullscreen":false}}"#;
        assert_eq!(parse_tauri(t), Some(WindowState { width: 1400, height: 900, x: 40, y: 30, maximized: true }));
        assert_eq!(parse_tauri(r#"{"other":{"width":800,"height":600}}"#).map(|s| s.width), Some(800), "single window, any label");
        assert_eq!(parse_tauri(r#"{"main":{"width":10,"height":10}}"#), None, "too small");
        assert_eq!(parse_tauri("not json"), None);
    }

    #[test]
    fn round_trips_through_prefs_and_keeps_the_normal_size_when_maximized() {
        let s = WindowState { width: 1200, height: 800, x: -5, y: 10, maximized: false };
        assert_eq!(parse_pref(&serde_json::to_string(&s).unwrap()), Some(s));
        let max_now = WindowState { width: 2560, height: 1400, x: 0, y: 0, maximized: true };
        assert_eq!(to_save(max_now, Some(s)), WindowState { maximized: true, ..s });
        assert_eq!(to_save(max_now, None), max_now);
    }
}
