//! Window-level actions: language (View › Language), Quit, the version shown in About, the system /
//! custom window frame, the keyboard shortcut sheet, and window size / position persistence.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::i18n;
use crate::msg::msg;
use crate::prefs::Prefs;
use crate::command_labels::{current_platform, sheet};
use lumio_domain::shortcuts::Platform;
use crate::window_state::{self, WindowState};
use crate::{AppWindow, ShellUi, ShortcutRow};

/// prefs.json key of the UI language (new: 0.6.0 kept it in unreadable webview storage); unset = OS locale.
pub const LANGUAGE_PREF_KEY: &str = "locale";

/// prefs.json key of "Use system window frame" (same key and values as 0.6.0 `windowFrame.svelte.ts`).
pub const NATIVE_FRAME_PREF_KEY: &str = "window-native-frame";

/// prefs.json key of the sidebar width in px (new key; 0.6.0 did not persist it).
pub const SIDEBAR_WIDTH_PREF_KEY: &str = "sidebar-width-px";

/// The sidebar width to start with: the saved one clamped to 0.6.0's 160–600 px, else `None`
/// (the default width).
pub fn sidebar_width(saved: Option<&str>) -> Option<f32> {
    let n = saved?.trim().parse::<f32>().ok().filter(|n| n.is_finite() && *n > 0.0)?;
    Some(n.round().clamp(160.0, 600.0))
}

/// Height of the docked command log until dragged (0.6.0 `shell.logHeight`; not persisted).
pub const LOG_HEIGHT_DEFAULT: f32 = 140.0;

/// The dock height after a drag: 60–500 px, rounded (0.6.0 `setLogHeight`).
pub fn log_height(h: f32) -> f32 {
    if h.is_finite() {
        h.round().clamp(60.0, 500.0)
    } else {
        LOG_HEIGHT_DEFAULT
    }
}

/// prefs.json key of the saved-queries panel's open state (0.6.0 `SQ_OPEN_KEY`, values `"true"` /
/// `"false"`; r422).
pub const SAVED_QUERIES_OPEN_PREF_KEY: &str = "saved-queries-open";

/// prefs.json key of the panel's body height in px (0.6.0 `SQ_HEIGHT_KEY`).
pub const SAVED_QUERIES_HEIGHT_PREF_KEY: &str = "saved-queries-height-px";

const SAVED_QUERIES_HEIGHT_DEFAULT: f32 = 180.0;

/// The panel body height after a drag: 80–500 px, rounded (0.6.0 `setSavedQueriesHeight`).
pub fn clamp_saved_queries_height(h: f32) -> f32 {
    h.round().clamp(80.0, 500.0)
}

/// The saved height: finite and > 0 clamped to 80–500, else 180 (0.6.0 `readSavedQueriesHeight`).
pub fn saved_queries_height(saved: Option<&str>) -> f32 {
    match saved.and_then(|s| s.trim().parse::<f32>().ok()) {
        Some(n) if n.is_finite() && n > 0.0 => clamp_saved_queries_height(n),
        _ => SAVED_QUERIES_HEIGHT_DEFAULT,
    }
}

/// Whether the saved-queries panel starts open: anything but `"false"` (0.6.0 `readSavedQueriesOpen`).
pub fn saved_queries_open(saved: Option<&str>) -> bool {
    saved != Some("false")
}

/// UI toolkit line of About (0.6.0 showed the webview engine there, ruling 18).
pub const UI_TOOLKIT: &str = "Slint 1.19";

static RESTART: AtomicBool = AtomicBool::new(false);

/// Ends the event loop (the confirmed Quit; `main` then saves the workspace, window and prefs).
pub fn quit_now() {
    let _ = slint::quit_event_loop();
}

/// Ends the event loop and starts the app again so every screen re-reads prefs.json (Reset to
/// default / Import settings). `main` skips the workspace snapshot then.
pub fn restart() {
    RESTART.store(true, Ordering::SeqCst);
    quit_now();
}

pub fn restart_requested() -> bool {
    RESTART.load(Ordering::SeqCst)
}

/// Starts a new instance of this executable (after the prefs were flushed).
pub fn relaunch() {
    match std::env::current_exe() {
        Ok(exe) => {
            if let Err(e) = std::process::Command::new(exe).args(std::env::args_os().skip(1)).spawn() {
                eprintln!("restart failed: {e}");
            }
        }
        Err(e) => eprintln!("restart failed: {e}"),
    }
}

/// The About dialog's build facts (0.6.0 `app_info`).
pub fn about_info() -> lumio_domain::about_info::AppInfo {
    let i = lumio_core::services::app::app_info();
    lumio_domain::about_info::AppInfo { version: i.version, commit: i.commit, build_date: i.build_date, os: i.os, arch: i.arch, ui: Some(UI_TOOLKIT.into()) }
}

/// The saved language if it is one we ship, else the OS locale's.
pub fn startup_language(saved: Option<&str>) -> &'static str {
    match saved {
        Some("en") => "en",
        Some("vi") => "vi",
        _ => i18n::os_language(),
    }
}

/// Whether the system frame is used (ruling 360): only for a saved "true", or on macOS unless "false".
pub fn native_frame(saved: Option<&str>, platform: Platform) -> bool {
    match saved {
        Some("true") => true,
        Some("false") => false,
        _ => platform == Platform::Mac,
    }
}

/// Windows: Slint's menu row instead of the native (muda) one, for the title bar (ruling 361). Call
/// first in `main`, before any thread exists.
pub fn use_slint_menu_bar_on_windows() {
    if cfg!(target_os = "windows") {
        std::env::set_var(NO_MUDA, "1");
    }
}

const NO_MUDA: &str = "SLINT_NO_MUDA";

/// Whether the MenuBar is the OS's (macOS global menu): then there is no Slint menu row.
pub fn native_menu_bar() -> bool {
    cfg!(target_os = "macos") && std::env::var_os(NO_MUDA).is_none()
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
    let info = about_info();
    {
        let g = ui.global::<ShellUi>();
        g.set_about_build(format!("{} · {}", info.commit, info.build_date).into());
        g.set_about_platform(lumio_domain::about_info::platform_label(&info.os, &info.arch).into());
        g.set_about_ui(UI_TOOLKIT.into());
        let weak = ui.as_weak();
        g.on_about_copy(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.invoke_copy_text(lumio_domain::about_info::info_text(&info).into());
            ui.global::<ShellUi>().set_about_copied(true);
            let weak = ui.as_weak();
            slint::Timer::single_shot(std::time::Duration::from_millis(1500), move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<ShellUi>().set_about_copied(false);
                }
            });
        });
    }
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

    // Replaced by controllers/commands.rs (asks first); kept for windows built without it.
    ui.on_quit(quit_now);

    let g = ui.global::<ShellUi>();
    g.set_saved_queries_open(saved_queries_open(prefs.get(SAVED_QUERIES_OPEN_PREF_KEY).as_deref()));
    g.set_saved_queries_height(saved_queries_height(prefs.get(SAVED_QUERIES_HEIGHT_PREF_KEY).as_deref()));
    g.on_clamp_saved_queries_height(clamp_saved_queries_height);
    let (p, weak) = (prefs.clone(), ui.as_weak());
    g.on_toggle_saved_queries(move || {
        let Some(ui) = weak.upgrade() else { return };
        let g = ui.global::<ShellUi>();
        let open = !g.get_saved_queries_open();
        g.set_saved_queries_open(open);
        p.set(SAVED_QUERIES_OPEN_PREF_KEY, if open { "true" } else { "false" });
    });
    let p = prefs.clone();
    g.on_saved_queries_resized(move |h| p.set(SAVED_QUERIES_HEIGHT_PREF_KEY, &clamp_saved_queries_height(h).to_string()));
    g.set_log_height(LOG_HEIGHT_DEFAULT);
    g.on_clamp_log_height(log_height);
    if let Some(c) = lumio_domain::commands::shortcut("view.commandPalette") {
        g.set_palette_combo(lumio_domain::shortcuts::format_combo(c, current_platform()).into());
    }
    g.set_shortcut_rows(ModelRc::new(VecModel::from(shortcut_rows(current_platform()))));
    let weak = ui.as_weak();
    ui.on_open_shortcuts(move || {
        if let Some(ui) = weak.upgrade() {
            ui.global::<ShellUi>().set_modal("shortcuts".into());
        }
    });

    g.set_native_frame(native_frame(prefs.get(NATIVE_FRAME_PREF_KEY).as_deref(), current_platform()));
    g.set_native_menu_bar(native_menu_bar());
    let (p, weak) = (prefs.clone(), ui.as_weak());
    g.on_set_native_frame(move |on| {
        if let Some(ui) = weak.upgrade() {
            ui.global::<ShellUi>().set_native_frame(on);
            p.set(NATIVE_FRAME_PREF_KEY, if on { "true" } else { "false" });
        }
    });
    if let Some(w) = sidebar_width(prefs.get(SIDEBAR_WIDTH_PREF_KEY).as_deref()) {
        g.set_sidebar_width(w);
    }
    let p = prefs.clone();
    g.on_sidebar_resized(move |w| {
        if let Some(w) = sidebar_width(Some(&w.to_string())) {
            p.set(SIDEBAR_WIDTH_PREF_KEY, &w.to_string());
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
    // The OS can maximize too (keyboard, snapping): re-read the state on every resize.
    let weak = ui.as_weak();
    g.on_sync_maximized(move || {
        if let Some(ui) = weak.upgrade() {
            ui.global::<ShellUi>().set_maximized(ui.window().is_maximized());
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
    fn the_own_title_bar_is_the_default_except_on_macos() {
        for p in [Platform::Other, Platform::Mac] {
            assert!(native_frame(Some("true"), p));
            assert!(!native_frame(Some("false"), p));
        }
        assert!(!native_frame(None, Platform::Other));
        assert!(!native_frame(Some(""), Platform::Other));
        assert!(native_frame(None, Platform::Mac));
    }

    #[test]
    fn the_sidebar_width_is_clamped_like_0_6_0() {
        assert_eq!(sidebar_width(None), None);
        assert_eq!(sidebar_width(Some("")), None);
        assert_eq!(sidebar_width(Some("abc")), None);
        assert_eq!(sidebar_width(Some("-5")), None);
        assert_eq!(sidebar_width(Some("300")), Some(300.0));
        assert_eq!(sidebar_width(Some("299.6")), Some(300.0));
        assert_eq!(sidebar_width(Some("90")), Some(160.0));
        assert_eq!(sidebar_width(Some("2000")), Some(600.0));
    }

    // shell.test.ts "saved queries section": open by default, only "false" closes it.
    #[test]
    fn the_saved_queries_panel_is_open_unless_saved_closed() {
        assert!(saved_queries_open(None));
        assert!(saved_queries_open(Some("true")));
        assert!(saved_queries_open(Some("")));
        assert!(!saved_queries_open(Some("false")));
    }

    // shell.test.ts "command log": closed by default at 140 px (the window's `log-open` / `log-height`
    // defaults are asserted in `server::ui_tests::tools_flow`).
    #[test]
    fn the_command_log_starts_closed() {
        assert_eq!(LOG_HEIGHT_DEFAULT, 140.0);
        assert_eq!(log_height(LOG_HEIGHT_DEFAULT), 140.0);
    }

    #[test]
    fn log_height_clamps_to_60_500() {
        assert_eq!(log_height(10.0), 60.0);
        assert_eq!(log_height(9999.0), 500.0);
        assert_eq!(log_height(200.4), 200.0);
        assert_eq!(log_height(f32::NAN), 140.0);
    }

    // shell.test.ts "saved queries section".
    #[test]
    fn defaults_open_with_height_180() {
        assert!(saved_queries_open(None));
        assert_eq!(saved_queries_height(None), 180.0);
        for bad in ["", "abc", "0", "-5", "NaN", "inf"] {
            assert_eq!(saved_queries_height(Some(bad)), 180.0, "{bad}");
        }
        assert_eq!(saved_queries_height(Some("240")), 240.0);
        assert_eq!(saved_queries_height(Some("20")), 80.0);
    }

    #[test]
    fn height_clamps_80_500_and_persists() {
        assert_eq!(clamp_saved_queries_height(20.0), 80.0);
        assert_eq!(clamp_saved_queries_height(900.0), 500.0);
        assert_eq!(clamp_saved_queries_height(240.6), 241.0);
        // `toggle_flips_and_persists` and the written pref values: `query::ui_tests::query_tab_flow`.
    }

    #[test]
    fn the_shortcut_sheet_has_a_title_row_per_group() {
        let rows = shortcut_rows(Platform::Other);
        assert_eq!(rows[0].label.key, "shortcuts_group_general");
        assert_eq!(rows[0].keys, "");
        assert!(rows.iter().any(|r| r.label.key == "palette_title" && r.keys == "Ctrl+K"));
    }
}
