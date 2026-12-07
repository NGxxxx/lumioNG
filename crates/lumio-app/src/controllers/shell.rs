//! Window-level actions: language (View › Language), Quit, the version shown in About, the system /
//! custom window frame, the keyboard shortcut sheet, and window size / position persistence.

use std::sync::Arc;

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::i18n;
use crate::msg::msg;
use crate::prefs::Prefs;
use crate::shortcuts::{sheet, Platform};
use crate::window_state::{self, WindowState};
use crate::{AppWindow, ShellUi, ShortcutRow};

/// prefs.json key for the UI language chosen in the native app. New key: 0.6.0 kept its choice in the
/// webview's localStorage (not readable), so without this key the OS locale decides.
pub const LANGUAGE_PREF_KEY: &str = "locale";

/// prefs.json key of "Use system window frame" (same key and values as 0.6.0 `windowFrame.svelte.ts`).
pub const NATIVE_FRAME_PREF_KEY: &str = "window-native-frame";

/// The saved language if it is one we ship, else the OS locale's.
pub fn startup_language(saved: Option<&str>) -> &'static str {
    match saved {
        Some("en") => "en",
        Some("vi") => "vi",
        _ => i18n::os_language(),
    }
}

/// Ruling: the system frame is the default (0.6.0 defaulted to its own title bar). A frameless Slint
/// window has no resize borders on Linux, so only an explicit "false" (the user picked LumioNG's title
/// bar in 0.6.0 or here) turns it off.
pub fn native_frame(saved: Option<&str>) -> bool {
    saved != Some("false")
}

fn select_language(ui: &AppWindow, lang: &str) {
    match i18n::select(lang) {
        Ok(()) => ui.set_language_key(lang.into()),
        Err(e) => eprintln!("language {lang}: {e}"),
    }
}

/// The shortcut sheet rows: a title row per group (empty keys), then its commands.
pub fn shortcut_rows(platform: Platform) -> Vec<ShortcutRow> {
    let mut rows = Vec::new();
    for (group, items) in sheet(platform) {
        rows.push(ShortcutRow { label: msg(&format!("shortcuts_group_{group}"), &[]), keys: Default::default() });
        rows.extend(items.into_iter().map(|(key, keys)| ShortcutRow { label: msg(key, &[]), keys: keys.into() }));
    }
    rows
}

/// Must run after the window is created (bundled translations need an existing component).
pub fn init(ui: &AppWindow, prefs: &Arc<Prefs>) {
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    select_language(ui, startup_language(prefs.get(LANGUAGE_PREF_KEY).as_deref()));

    let (p, weak) = (prefs.clone(), ui.as_weak());
    ui.on_set_language(move |lang| {
        let Some(ui) = weak.upgrade() else { return };
        let lang = match lang.as_str() {
            "vi" => "vi",
            _ => "en",
        };
        select_language(&ui, lang);
        p.set(LANGUAGE_PREF_KEY, lang);
    });

    ui.on_quit(|| {
        let _ = slint::quit_event_loop();
    });

    let g = ui.global::<ShellUi>();
    g.set_shortcut_rows(ModelRc::new(VecModel::from(shortcut_rows(Platform::current()))));
    let weak = ui.as_weak();
    ui.on_open_shortcuts(move || {
        if let Some(ui) = weak.upgrade() {
            ui.global::<ShellUi>().set_modal("shortcuts".into());
        }
    });

    g.set_native_frame(native_frame(prefs.get(NATIVE_FRAME_PREF_KEY).as_deref()));
    let (p, weak) = (prefs.clone(), ui.as_weak());
    g.on_set_native_frame(move |on| {
        if let Some(ui) = weak.upgrade() {
            ui.global::<ShellUi>().set_native_frame(on);
            p.set(NATIVE_FRAME_PREF_KEY, if on { "true" } else { "false" });
        }
    });
    let weak = ui.as_weak();
    g.on_minimize(move || {
        if let Some(ui) = weak.upgrade() {
            ui.window().set_minimized(true);
        }
    });
    let weak = ui.as_weak();
    g.on_toggle_maximize(move || {
        if let Some(ui) = weak.upgrade() {
            let max = !ui.window().is_maximized();
            ui.window().set_maximized(max);
            ui.global::<ShellUi>().set_maximized(max);
        }
    });
}

/// The saved window state: prefs.json, else (first run after 0.6.0) the Tauri plugin's file.
pub fn saved_window_state(prefs: &Prefs, config_dir: Option<&std::path::Path>) -> Option<WindowState> {
    if let Some(s) = prefs.get(window_state::PREF_KEY).as_deref().and_then(window_state::parse_pref) {
        return Some(s);
    }
    let text = std::fs::read_to_string(config_dir?.join(window_state::TAURI_FILE)).ok()?;
    window_state::parse_tauri(&text)
}

/// Restores size, position and maximized before the window is shown.
pub fn restore_window(ui: &AppWindow, state: Option<WindowState>) {
    let Some(s) = state else { return };
    let w = ui.window();
    w.set_size(slint::PhysicalSize::new(s.width, s.height));
    w.set_position(slint::PhysicalPosition::new(s.x, s.y));
    if s.maximized {
        w.set_maximized(true);
        ui.global::<ShellUi>().set_maximized(true);
    }
}

/// Saves the window state at exit (a maximized window keeps its previous normal size).
pub fn save_window(ui: &AppWindow, prefs: &Prefs, previous: Option<WindowState>) {
    let w = ui.window();
    let (size, pos) = (w.size(), w.position());
    let now = WindowState { width: size.width, height: size.height, x: pos.x, y: pos.y, maximized: w.is_maximized() };
    let s = window_state::to_save(now, previous);
    if s.usable() {
        if let Ok(json) = serde_json::to_string(&s) {
            prefs.set(window_state::PREF_KEY, &json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_shipped_language_wins_over_the_os_locale() {
        assert_eq!(startup_language(Some("vi")), "vi");
        assert_eq!(startup_language(Some("en")), "en");
    }

    #[test]
    fn an_unknown_or_missing_saved_language_falls_back_to_the_os_locale() {
        assert_eq!(startup_language(Some("fr")), i18n::os_language());
        assert_eq!(startup_language(None), i18n::os_language());
    }

    #[test]
    fn the_system_frame_is_on_unless_explicitly_turned_off() {
        assert!(native_frame(None));
        assert!(native_frame(Some("true")));
        assert!(!native_frame(Some("false")));
    }

    #[test]
    fn the_shortcut_sheet_has_a_title_row_per_group() {
        let rows = shortcut_rows(Platform::Other);
        assert_eq!(rows[0].label.key, "shortcuts_group_general");
        assert_eq!(rows[0].keys, "");
        assert!(rows.iter().any(|r| r.label.key == "palette_title" && r.keys == "Ctrl+K"));
    }
}
