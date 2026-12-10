//! Toolbar Run (filter / sort / fields), filter history and saved view presets.

use std::sync::Arc;

use lumio_domain::filter::{add_condition, parse_filter, FilterOp};
use lumio_domain::filter_history::push_filter;
use lumio_domain::search::compile_search;
use lumio_domain::view_presets::{upsert_preset, ViewMode, ViewPreset};

use crate::bridge::lock;
use crate::controllers::collection_toolbar::{self as tb, HISTORY_KEY, PRESETS_KEY};
use crate::controllers::grid_bridge::{self as gb, View};

use slint::{ModelRc, SharedString, VecModel};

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

    /// Fills the Views dropdown with the saved views of the tab's namespace.
    pub(super) fn push_views(&self, id: u64) {
        let Some(ns) = lock(&self.st).tab(id).map(|t| t.ns()) else { return };
        let names: Vec<SharedString> = tb::load_presets(self.prefs.get(PRESETS_KEY).as_deref(), &ns).into_iter().map(|p| p.name.into()).collect();
        self.b.with_ui(|ui| ui.global::<CollUi>().set_view_presets(ModelRc::new(VecModel::from(names))));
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
        self.push_views(id);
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
        self.push_views(id);
    }

    /// 0.6.0 `filterBy` (cell menu "Filter by this value" / "Exclude this value" / "Filter: field
    /// exists" / "is empty", header menu "field exists" / "missing"): merges `path op value` into the
    /// applied filter (never an unapplied draft) and re-applies the filter only (0.6.0 `applyFilter`):
    /// the applied sort and fields and the Sort / Fields drafts stay. An applied filter that no longer
    /// parses is reported, not overwritten.
    pub(super) fn filter_by(self: &Arc<Self>, id: u64, path: &str, op: FilterOp, value: Option<&serde_json::Value>) {
        let ns = {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            match add_condition(&t.filter, path, op, value) {
                Ok(text) => {
                    t.toolbar_error = "";
                    t.filter = if text == "{}" { String::new() } else { text.clone() };
                    t.drafts.filter = text;
                    t.page = 1;
                    t.loaded = None;
                    t.all_shown = false;
                    Some((t.ns(), t.drafts.filter.clone()))
                }
                Err(key) => {
                    t.toolbar_error = key;
                    None
                }
            }
        };
        let Some((ns, typed)) = ns else {
            self.b.with_ui(|ui| self.push(ui));
            return;
        };
        let history = tb::load_history(self.prefs.get(HISTORY_KEY).as_deref(), &ns);
        if let Some(next) = push_filter(&history, &typed, now_ms()) {
            self.prefs.set(HISTORY_KEY, &tb::save_history(self.prefs.get(HISTORY_KEY).as_deref(), &ns, &next));
        }
        self.load(id, true);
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
