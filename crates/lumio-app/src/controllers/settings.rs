//! App-wide settings of the View and Tools menus (port of `settings.svelte.ts`,
//! `collectionSort.svelte.ts` and the reset / export / import actions). Same prefs keys and values as
//! 0.6.0. There is no settings screen: the View menu holds Appearance (theme, UI size,
//! density, language, window frame), Navigator (sort collections, system databases), Editing (wrap
//! long lines) and Reset to default; Tools holds Export / Import settings.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use lumio_core::services::prefs::{prefs_export, prefs_import};
use lumio_domain::namespaces::CollectionSortMode;
use lumio_domain::prefs_migration::MIGRATED_KEY;
use slint::ComponentHandle;

use super::sessions::Sessions;
use super::toasts;
use crate::bridge::Bridge;
use crate::msg::{msg, raw_error_text};
use crate::prefs::Prefs;
use crate::{AppWindow, ShellUi, Theme, ToastLevel};

pub const DENSITY_KEY: &str = "grid-density";
pub const WRAP_KEY: &str = "wrap-long-lines";
pub const SYSTEM_DBS_KEY: &str = "show-system-databases";
pub const SORT_KEY: &str = "collection-sort";

/// Grid row density (0.6.0 `Density`); `Comfortable` is the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Density {
    Compact,
    Comfortable,
    Spacious,
}

impl Density {
    pub fn parse(v: Option<&str>) -> Density {
        match v {
            Some("compact") => Density::Compact,
            Some("spacious") => Density::Spacious,
            _ => Density::Comfortable,
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Density::Compact => "compact",
            Density::Comfortable => "comfortable",
            Density::Spacious => "spacious",
        }
    }
    /// Row height relative to the default: 0.6.0 used 24 / 28 / 32 px (`DENSITY_ROW_H`); the Slint grid
    /// derives its comfortable height from the UI size (ruling 54), the others keep 0.6.0's ratios.
    pub fn factor(self) -> f32 {
        match self {
            Density::Compact => 24.0 / 28.0,
            Density::Comfortable => 1.0,
            Density::Spacious => 32.0 / 28.0,
        }
    }
}

static DENSITY: AtomicU8 = AtomicU8::new(1);

fn set_density_global(d: Density) {
    DENSITY.store(d as u8, Ordering::Relaxed);
}

/// The current density's row-height factor (read by the grids).
pub fn density_factor() -> f32 {
    match DENSITY.load(Ordering::Relaxed) {
        0 => Density::Compact,
        2 => Density::Spacious,
        _ => Density::Comfortable,
    }
    .factor()
}

/// 0.6.0 `readSaved` of `collectionSort`: anything unknown is "default".
pub fn parse_sort(v: Option<&str>) -> CollectionSortMode {
    v.and_then(CollectionSortMode::parse).unwrap_or_default()
}

fn read_bool(prefs: &Prefs, key: &str) -> bool {
    prefs.get(key).as_deref() == Some("true")
}

fn bool_str(v: bool) -> &'static str {
    if v {
        "true"
    } else {
        "false"
    }
}

/// What "Reset to default" keeps: only the one-time migration marker (0.6.0 `prefs.clear`).
pub fn reset_entries(current: Option<String>) -> HashMap<String, String> {
    current.map(|v| HashMap::from([(MIGRATED_KEY.to_string(), v)])).unwrap_or_default()
}

pub struct Settings {
    b: Bridge,
    prefs: Arc<Prefs>,
    sessions: Arc<Sessions>,
}

impl Settings {
    pub fn new(b: Bridge, prefs: Arc<Prefs>, sessions: Arc<Sessions>) -> Arc<Settings> {
        Arc::new(Settings { b, prefs, sessions })
    }

    /// Reads the saved values, pushes them to the window and the sidebar, and wires the menu callbacks.
    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<ShellUi>();
        let density = Density::parse(self.prefs.get(DENSITY_KEY).as_deref());
        set_density_global(density);
        g.set_density(density.key().into());
        g.set_wrap_long_lines(read_bool(&self.prefs, WRAP_KEY));
        g.set_show_system_dbs(read_bool(&self.prefs, SYSTEM_DBS_KEY));
        g.set_collection_sort(parse_sort(self.prefs.get(SORT_KEY).as_deref()).as_str().into());
        self.push_view_options(ui);

        let me = self.clone();
        g.on_set_density(move |d| me.set_density(Density::parse(Some(d.as_str()))));
        let me = self.clone();
        g.on_set_wrap(move |v| {
            me.prefs.set(WRAP_KEY, bool_str(v));
            me.b.with_ui(|ui| ui.global::<ShellUi>().set_wrap_long_lines(v));
        });
        let me = self.clone();
        g.on_set_show_system_dbs(move |v| {
            me.prefs.set(SYSTEM_DBS_KEY, bool_str(v));
            me.b.with_ui(|ui| {
                ui.global::<ShellUi>().set_show_system_dbs(v);
                me.push_view_options(ui);
            });
        });
        let me = self.clone();
        g.on_set_collection_sort(move |mode| {
            let mode = parse_sort(Some(mode.as_str()));
            me.prefs.set(SORT_KEY, mode.as_str());
            me.b.with_ui(|ui| {
                ui.global::<ShellUi>().set_collection_sort(mode.as_str().into());
                me.push_view_options(ui);
            });
        });
        let me = self.clone();
        g.on_confirm_reset(move || me.reset_to_default());
    }

    fn push_view_options(&self, ui: &AppWindow) {
        let g = ui.global::<ShellUi>();
        self.sessions.set_view_options(parse_sort(Some(g.get_collection_sort().as_str())), g.get_show_system_dbs());
    }

    pub fn set_density(&self, d: Density) {
        self.prefs.set(DENSITY_KEY, d.key());
        set_density_global(d);
        self.b.with_ui(|ui| {
            ui.global::<ShellUi>().set_density(d.key().into());
            super::grid_bridge::set_row_height(super::collection_tabs::row_height(ui.global::<Theme>().get_font_size()));
        });
    }

    pub fn toggle_wrap(&self) {
        self.b.with_ui(|ui| {
            let g = ui.global::<ShellUi>();
            g.invoke_set_wrap(!g.get_wrap_long_lines());
        });
    }

    /// View › Reset to default, after its confirmation: clears every UI preference (never saved
    /// connections / queries, which live in their own files) and restarts the app.
    pub fn reset_to_default(&self) {
        self.prefs.replace_all(reset_entries(self.prefs.get(MIGRATED_KEY)));
        self.b.with_ui(|ui| ui.global::<ShellUi>().set_modal("".into()));
        super::shell::restart();
    }

    /// Tools › Export settings…: a save dialog, then the stored prefs without secrets.
    pub fn export_settings(&self) {
        let (core, prefs) = (self.b.core.clone(), self.prefs.clone());
        self.b.run(
            async move {
                let path = super::docs::picker::save_file("lumio-settings.json".into(), "json".into()).await?;
                let p = prefs.clone();
                // The file must hold the latest values: wait for the writer off the UI thread.
                let _ = tokio::task::spawn_blocking(move || p.flush()).await;
                Some(prefs_export(core, path).await)
            },
            |ui, res| match res {
                None => {}
                Some(Ok(())) => toasts::push(ui, ToastLevel::Info, msg("settings_exported", &[])),
                Some(Err(e)) => toasts::push(ui, ToastLevel::Error, msg("settings_export_failed", &[&raw_error_text(&e)])),
            },
        );
    }

    /// Tools › Import settings…: replaces every preference with the file's (current `mcp-*`, `audit-*`,
    /// `workspace-*` values kept by the core) and restarts the app so every screen re-reads them.
    pub fn import_settings(self: &Arc<Self>) {
        let (core, prefs, me) = (self.b.core.clone(), self.prefs.clone(), self.clone());
        self.b.run(
            async move {
                let f = rfd::AsyncFileDialog::new().add_filter("JSON", &["json"]).pick_file().await?;
                let path = f.path().to_string_lossy().into_owned();
                let p = prefs.clone();
                let _ = tokio::task::spawn_blocking(move || p.flush()).await;
                Some(prefs_import(core, path))
            },
            move |ui, res| match res {
                None => {}
                Some(Ok(mut entries)) => {
                    entries.insert(MIGRATED_KEY.to_string(), "1".to_string());
                    me.prefs.replace_all(entries.into_iter().collect());
                    super::shell::restart();
                }
                Some(Err(e)) => toasts::push(ui, ToastLevel::Error, msg("settings_import_failed", &[&raw_error_text(&e)])),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn density_reads_the_0_6_0_values_and_defaults_to_comfortable() {
        assert_eq!(Density::parse(Some("compact")), Density::Compact);
        assert_eq!(Density::parse(Some("spacious")), Density::Spacious);
        assert_eq!(Density::parse(Some("comfortable")), Density::Comfortable);
        assert_eq!(Density::parse(Some("huge")), Density::Comfortable);
        assert_eq!(Density::parse(None), Density::Comfortable);
        for d in [Density::Compact, Density::Comfortable, Density::Spacious] {
            assert_eq!(Density::parse(Some(d.key())), d);
        }
    }

    #[test]
    fn density_keeps_the_0_6_0_row_height_ratios() {
        // 24 / 28 / 32 px in 0.6.0; the comfortable height is the UI-size based one (24 px at 13 px text).
        let h = |d: Density| (13.0f32 * 1.85 * d.factor()).round();
        assert_eq!(h(Density::Comfortable), 24.0);
        assert!(h(Density::Compact) < h(Density::Comfortable) && h(Density::Comfortable) < h(Density::Spacious));
        assert_eq!(h(Density::Compact), 21.0);
        assert_eq!(h(Density::Spacious), 27.0);
    }

    #[test]
    fn collection_sort_reads_the_0_6_0_values() {
        assert_eq!(parse_sort(Some("asc")), CollectionSortMode::Asc);
        assert_eq!(parse_sort(Some("desc")), CollectionSortMode::Desc);
        assert_eq!(parse_sort(Some("default")), CollectionSortMode::Default);
        assert_eq!(parse_sort(Some("zzz")), CollectionSortMode::Default);
        assert_eq!(parse_sort(None), CollectionSortMode::Default);
    }

    #[test]
    fn reset_keeps_only_the_migration_marker() {
        assert_eq!(reset_entries(Some("1".into())), HashMap::from([(MIGRATED_KEY.to_string(), "1".to_string())]));
        assert!(reset_entries(None).is_empty());
    }
}
