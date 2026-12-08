//! Toolbar Run (filter / sort / fields), filter history and saved view presets.

use std::sync::Arc;

use lumio_domain::filter::parse_filter;
use lumio_domain::filter_history::push_filter;
use lumio_domain::search::compile_search;
use lumio_domain::view_presets::{upsert_preset, ViewMode, ViewPreset};

use crate::bridge::lock;
use crate::controllers::collection_toolbar::{self as tb, HISTORY_KEY, PRESETS_KEY};
use crate::controllers::grid_bridge::{self as gb, View};
use crate::msg::{msg, raw};

use super::*;

impl CollectionTabs {
    /// A toolbar field was edited. The quick search applies at once (an invalid pattern shows all
    /// rows and marks the field).
    pub(crate) fn draft_changed(&self, id: u64, kind: &str, text: String) {
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            match kind {
                "filter" => t.drafts.filter = text.clone(),
                "sort" => t.drafts.sort = text.clone(),
                "projection" => t.drafts.projection = text.clone(),
                "search" => t.drafts.search = text.clone(),
                _ => {}
            }
        }
        if kind == "search" {
            gb::set_search(id, compile_search(&text));
            self.b.with_ui(|ui| self.push(ui));
        }
    }

    /// Run: validates the three fields, applies them and reloads from page 1 (records the filter in
    /// the history). A validation error stays under the toolbar until the next Run.
    pub(crate) fn run(self: &Arc<Self>, id: u64) {
        let applied = {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            let parsed = parse_filter(&t.drafts.filter)
                .and_then(|f| tb::parse_sort_text(&t.drafts.sort).map(|s| (f, s)))
                .and_then(|(f, s)| tb::parse_projection_text(&t.drafts.projection).map(|h| (f, s, h)));
            match parsed {
                Err(key) => {
                    t.toolbar_error = key;
                    None
                }
                Ok((filter, sort, hidden)) => {
                    t.toolbar_error = "";
                    t.filter = if filter == "{}" { String::new() } else { filter };
                    t.sort = sort.clone();
                    t.page = 1;
                    t.loaded = None;
                    t.all_shown = false;
                    Some((t.ns(), t.drafts.filter.trim().to_string(), sort, hidden, t.saved.pinned.clone()))
                }
            }
        };
        let Some((ns, typed, sort, hidden, pinned)) = applied else {
            self.b.with_ui(|ui| self.push(ui));
            return;
        };
        let history = tb::load_history(self.prefs.get(HISTORY_KEY).as_deref(), &ns);
        if let Some(next) = push_filter(&history, &typed, now_ms()) {
            self.prefs.set(HISTORY_KEY, &tb::save_history(self.prefs.get(HISTORY_KEY).as_deref(), &ns, &next));
        }
        gb::set_sort_indicators(id, sort);
        gb::set_columns(id, &hidden, &pinned);
        self.save_layout(id);
        self.load(id, true);
    }

    pub(super) fn open_views(&self, id: u64, x: f32, y: f32) {
        let Some(ns) = lock(&self.st).tab(id).map(|t| t.ns()) else { return };
        let presets = tb::load_presets(self.prefs.get(PRESETS_KEY).as_deref(), &ns);
        let mut rows = vec![menu_heading(msg("views_title", &[]))];
        if presets.is_empty() {
            rows.push(menu_row(msg("views_empty", &[]), "", false));
        } else {
            rows.extend(presets.iter().enumerate().map(|(i, p)| menu_row(raw(p.name.clone()), &format!("view:{i}"), true)));
            rows.push(menu_heading(msg("views_delete", &[])));
            rows.extend(presets.iter().enumerate().map(|(i, p)| menu_row(raw(p.name.clone()), &format!("view_del:{i}"), true)));
        }
        self.show_menu(MenuCtx { tab: id, view: View::Table, row: None, path: None }, rows, x, y);
    }

    /// Saves the current filter, sort, columns and view under `name` (replaces a same-named view).
    pub(crate) fn save_view(&self, id: u64, name: &str) {
        if name.trim().is_empty() {
            return;
        }
        let pinned = gb::table_layout(id).map(|l| l.pinned).unwrap_or_default();
        let Some((ns, preset)) = lock(&self.st).tab(id).map(|t| {
            let preset = ViewPreset {
                name: name.to_string(),
                filter: if t.filter.is_empty() { "{}".to_string() } else { t.filter.clone() },
                sort: t.sort.clone(),
                hidden: t.saved.hidden.clone(),
                pinned,
                // 0.6.0 presets know Grid / Tree only: the JSON view is saved as Grid.
                mode: if t.view == View::Tree { ViewMode::Tree } else { ViewMode::Grid },
            };
            (t.ns(), preset)
        }) else {
            return;
        };
        let stored = self.prefs.get(PRESETS_KEY);
        let next = upsert_preset(&tb::load_presets(stored.as_deref(), &ns), preset);
        self.prefs.set(PRESETS_KEY, &tb::save_presets(stored.as_deref(), &ns, &next));
    }

    pub(super) fn apply_view(self: &Arc<Self>, id: u64, index: usize) {
        let Some(ns) = lock(&self.st).tab(id).map(|t| t.ns()) else { return };
        let Some(p) = tb::load_presets(self.prefs.get(PRESETS_KEY).as_deref(), &ns).into_iter().nth(index) else { return };
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            t.drafts.filter = if p.filter.trim() == "{}" { String::new() } else { p.filter.clone() };
            t.drafts.sort = tb::sort_text(&p.sort);
            t.drafts.projection = tb::projection_text(&p.hidden);
            t.view = if p.mode == ViewMode::Tree { View::Tree } else { View::Table };
        }
        gb::set_columns(id, &p.hidden, &p.pinned);
        self.run(id);
    }

    pub(super) fn delete_view(&self, id: u64, index: usize) {
        let Some(ns) = lock(&self.st).tab(id).map(|t| t.ns()) else { return };
        let stored = self.prefs.get(PRESETS_KEY);
        let mut list = tb::load_presets(stored.as_deref(), &ns);
        if index < list.len() {
            list.remove(index);
            self.prefs.set(PRESETS_KEY, &tb::save_presets(stored.as_deref(), &ns, &list));
        }
    }

    pub(super) fn apply_history(self: &Arc<Self>, id: u64, index: usize) {
        let Some(ns) = lock(&self.st).tab(id).map(|t| t.ns()) else { return };
        let Some(e) = tb::load_history(self.prefs.get(HISTORY_KEY).as_deref(), &ns).into_iter().nth(index) else { return };
        if let Some(t) = lock(&self.st).tab(id) {
            t.drafts.filter = e.text;
        }
        self.run(id);
    }
}
