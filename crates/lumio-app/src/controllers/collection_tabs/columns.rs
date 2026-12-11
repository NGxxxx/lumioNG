//! Sort editor and fields chooser popovers of the collection toolbar (0.6.0 CollectionToolbar
//! "Sort ▾" / "Fields ▾" dropdowns). A sort change reloads at once (0.6.0
//! `addSort` / `toggleSortDirAt` / `moveSort` / `removeSort` / `clearSort`); the fields chooser
//! edits a draft of the hidden columns that Apply turns into the server-side projection
//! (0.6.0 `applyProjection`; `_id` stays locked).

use std::sync::Arc;

use lumio_domain::grid::{add_sort_key, move_sort_key, remove_sort_key, toggle_sort_dir, SortDir, SortKey};
use slint::{ComponentHandle, ModelRc, VecModel};

use super::{menu_heading, menu_row, CollectionTabs, MenuCtx};
use crate::bridge::lock;
use crate::controllers::grid_bridge::{self as gb, View};
use crate::controllers::grid_layout::{SavedLayout, LAYOUT_KEY};
use crate::msg::{msg, raw};
use crate::{AppWindow, CollUi, FieldChoice, GridMenuRow, SortKeyRow};

/// Most columns listed in the column chooser menu (the popup does not scroll).
const CHOOSER_MAX: usize = 40;

/// Text after "Sort" on the button (0.6.0 `sortSummary`): `" name▲ +1"`, empty without a sort.
pub fn sort_summary(keys: &[SortKey]) -> String {
    let Some(first) = keys.first() else { return String::new() };
    let arrow = if first.dir == SortDir::Asc { "▲" } else { "▼" };
    let extra = if keys.len() > 1 { format!(" +{}", keys.len() - 1) } else { String::new() };
    format!(" {}{arrow}{extra}", first.path)
}

/// The sort keys after a popover action (`op` on `path`).
pub fn apply_sort_op(keys: &[SortKey], op: &str, path: &str) -> Vec<SortKey> {
    match op {
        "reverse" => toggle_sort_dir(keys, path),
        "up" => move_sort_key(keys, path, -1),
        "down" => move_sort_key(keys, path, 1),
        "remove" => remove_sort_key(keys, path),
        "add" => add_sort_key(keys, path),
        "clear" => Vec::new(),
        _ => keys.to_vec(),
    }
}

/// Every column of the tab (`_id` first, then the shown order, then the hidden ones) with its
/// hidden flag.
fn all_columns(id: u64) -> Vec<(String, bool)> {
    let Some(l) = gb::table_layout(id) else { return Vec::new() };
    let mut out: Vec<(String, bool)> = l.order.iter().filter(|p| !l.hidden.contains(p)).map(|p| (p.clone(), false)).collect();
    out.extend(l.hidden.iter().map(|p| (p.clone(), true)));
    out.sort_by_key(|(p, _)| p != "_id");
    out
}

/// `(choices, all ticked, some ticked)` of the fields chooser for `hidden` (the draft).
pub fn field_choices(columns: &[String], hidden: &[String]) -> (Vec<(String, bool, bool)>, bool, bool) {
    let rows: Vec<(String, bool, bool)> = columns.iter().map(|p| (p.clone(), p == "_id" || !hidden.contains(p), p == "_id")).collect();
    let unlocked: Vec<&(String, bool, bool)> = rows.iter().filter(|r| !r.2).collect();
    let all = unlocked.iter().all(|r| r.1);
    let some = unlocked.iter().any(|r| r.1);
    (rows, all, some)
}

impl CollectionTabs {
    pub(super) fn wire_columns(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<CollUi>();
        let me = self.clone();
        g.on_sort_op(move |op, path| me.with_current(|me, id| me.sort_op(id, op.as_str(), path.as_str())));
        let me = self.clone();
        g.on_fields_open(move || me.with_current(|me, id| me.fields_open(id)));
        let me = self.clone();
        g.on_fields_toggle(move |p| me.with_current(|me, id| me.fields_edit(id, |h| {
            let p = p.to_string();
            if p == "_id" {
                return;
            }
            match h.iter().position(|x| *x == p) {
                Some(i) => {
                    h.remove(i);
                }
                None => h.push(p),
            }
        })));
        let me = self.clone();
        g.on_fields_all_toggle(move |on| {
            me.with_current(|me, id| {
                let cols: Vec<String> = all_columns(id).into_iter().map(|(p, _)| p).filter(|p| p != "_id").collect();
                me.fields_edit(id, |h| *h = if on { Vec::new() } else { cols });
            });
        });
        let me = self.clone();
        g.on_fields_apply(move || me.with_current(|me, id| me.fields_apply(id)));
        let me = self.clone();
        g.on_menu_filter_edited(move |_| me.ref_filter_edited());
    }

    fn sort_op(self: &Arc<Self>, id: u64, op: &str, path: &str) {
        let Some(keys) = lock(&self.st).tab(id).map(|t| t.sort.clone()) else { return };
        let next = apply_sort_op(&keys, op, path);
        if next != keys {
            self.set_sort(id, next);
        }
    }

    /// Opening the chooser: the draft starts from the applied hidden columns.
    fn fields_open(&self, id: u64) {
        let hidden = gb::table_layout(id).map(|l| l.hidden).unwrap_or_default();
        lock(&self.st).fields_draft = Some((id, hidden));
        self.b.with_ui(|ui| self.push_columns(ui, id));
    }

    fn fields_edit(&self, id: u64, f: impl FnOnce(&mut Vec<String>)) {
        {
            let mut st = lock(&self.st);
            match st.fields_draft.as_mut() {
                Some((tab, h)) if *tab == id => f(h),
                _ => return,
            }
        }
        self.b.with_ui(|ui| self.push_columns(ui, id));
    }

    /// Apply: the draft becomes the hidden columns, left out by the server (reload, as r52).
    fn fields_apply(self: &Arc<Self>, id: u64) {
        let Some(hidden) = lock(&self.st).fields_draft.take().filter(|(t, _)| *t == id).map(|(_, h)| h) else { return };
        let pinned = gb::table_layout(id).map(|l| l.pinned).unwrap_or_default();
        gb::set_columns(id, &hidden, &pinned);
        self.save_layout(id);
        self.load(id, false);
    }

    /// The popovers' models for tab `id` (part of `push`). UI thread.
    pub(super) fn push_columns(&self, ui: &AppWindow, id: u64) {
        let g = ui.global::<CollUi>();
        let cols = all_columns(id);
        let sort = lock(&self.st).tab(id).map(|t| t.sort.clone()).unwrap_or_default();
        g.set_sort_summary(sort_summary(&sort).into());
        g.set_sort_keys(ModelRc::new(VecModel::from(sort.iter().map(|k| SortKeyRow { path: k.path.as_str().into(), dir: k.dir.as_i32() }).collect::<Vec<_>>())));
        let sortable: Vec<slint::SharedString> = cols.iter().filter(|(p, _)| !sort.iter().any(|k| &k.path == p)).map(|(p, _)| p.as_str().into()).collect();
        g.set_sort_fields(ModelRc::new(VecModel::from(sortable)));
        let shown = cols.iter().filter(|(_, h)| !h).count();
        g.set_fields_summary(format!("{shown}/{}", cols.len()).into());
        let draft = lock(&self.st).fields_draft.clone().filter(|(t, _)| *t == id).map(|(_, h)| h);
        let hidden = draft.unwrap_or_else(|| cols.iter().filter(|(_, h)| *h).map(|(p, _)| p.clone()).collect());
        let paths: Vec<String> = cols.into_iter().map(|(p, _)| p).collect();
        let (rows, all, some) = field_choices(&paths, &hidden);
        g.set_field_choices(ModelRc::new(VecModel::from(rows.into_iter().map(|(path, shown, locked)| FieldChoice { path: path.into(), shown, locked }).collect::<Vec<_>>())));
        g.set_fields_all_checked(all);
        g.set_fields_some(some);
    }

    /// The table's columns (shown and hidden) as `(path, hidden)`, `_id` first.
    pub(super) fn chooser_columns(&self, id: u64) -> Vec<(String, bool)> {
        let Some(l) = gb::table_layout(id) else { return Vec::new() };
        let mut out: Vec<(String, bool)> = l.order.iter().filter(|p| !l.hidden.contains(p)).map(|p| (p.clone(), false)).collect();
        out.extend(l.hidden.iter().map(|p| (p.clone(), true)));
        out.sort_by_key(|(p, _)| p != "_id");
        out.truncate(CHOOSER_MAX);
        out
    }

    /// Column chooser: one row per column (checked = shown); a click toggles it and reopens the menu.
    pub(super) fn open_columns(&self, id: u64, x: f32, y: f32) {
        let mut rows = vec![menu_heading(msg("export_wizard_columns", &[]))];
        rows.extend(
            self.chooser_columns(id)
                .iter()
                .enumerate()
                .map(|(i, (p, hidden))| GridMenuRow { check: if *hidden { 1 } else { 2 }, ..menu_row(raw(p.clone()), &format!("col:{i}"), p != "_id") }),
        );
        rows.push(menu_row(msg("cmd_reset_layout", &[]), "reset_layout", true));
        self.show_menu(MenuCtx { tab: id, view: View::Table, row: None, path: None, cell: None }, rows, x, y);
    }

    pub(super) fn toggle_column(self: &Arc<Self>, id: u64, index: usize) {
        let Some((path, hidden)) = self.chooser_columns(id).into_iter().nth(index) else { return };
        gb::set_hidden(id, &path, !hidden);
        self.save_layout(id);
        // Hidden columns are left out by the server (0.6.0 projection): reload, then reopen the chooser.
        self.load(id, false);
        let (x, y) = crate::controllers::grid_menu::anchor(&self.b.ui);
        self.open_columns(id, x, y);
    }

    /// 0.6.0 `resetLayout`: forget the remembered layout (widths, hidden, pinned, order, sort, view)
    /// and reload from the first page.
    pub(super) fn reset_layout(self: &Arc<Self>, id: u64) {
        let ns = {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            t.saved = SavedLayout::default();
            t.sort.clear();
            t.view = View::Table;
            t.drafts.sort.clear();
            t.drafts.projection.clear();
            t.page = 1;
            t.loaded = None;
            t.ns()
        };
        self.prefs.set(LAYOUT_KEY, &crate::controllers::grid_layout::clear_layout(self.prefs.get(LAYOUT_KEY).as_deref(), &ns));
        // Fresh views: computed widths, no pins / order.
        gb::remove(id);
        self.create_views(id, &SavedLayout::default(), Vec::new());
        self.b.with_ui(|ui| self.push(ui));
        self.load(id, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(p: &str, dir: SortDir) -> SortKey {
        SortKey { path: p.into(), dir }
    }

    // 0.6.0 CollectionToolbar `sortSummary`.
    #[test]
    fn sort_summary_names_the_first_key_and_counts_the_rest() {
        assert_eq!(sort_summary(&[]), "");
        assert_eq!(sort_summary(&[k("name", SortDir::Asc)]), " name▲");
        assert_eq!(sort_summary(&[k("age", SortDir::Desc), k("name", SortDir::Asc), k("x", SortDir::Asc)]), " age▼ +2");
    }

    #[test]
    fn sort_ops_edit_the_keys() {
        let keys = vec![k("a", SortDir::Asc), k("b", SortDir::Desc)];
        assert_eq!(apply_sort_op(&keys, "reverse", "a")[0].dir, SortDir::Desc);
        assert_eq!(apply_sort_op(&keys, "up", "b")[0].path, "b");
        assert_eq!(apply_sort_op(&keys, "down", "a")[1].path, "a");
        assert_eq!(apply_sort_op(&keys, "remove", "a"), vec![k("b", SortDir::Desc)]);
        assert_eq!(apply_sort_op(&keys, "add", "c").last().map(|k| k.path.as_str()), Some("c"));
        assert!(apply_sort_op(&keys, "clear", "").is_empty());
        assert_eq!(apply_sort_op(&keys, "nope", "a"), keys);
    }

    #[test]
    fn field_choices_lock_id_and_report_all_or_some() {
        let cols: Vec<String> = ["_id", "a", "b"].iter().map(|s| s.to_string()).collect();
        let (rows, all, some) = field_choices(&cols, &[]);
        assert!(all && some);
        assert_eq!(rows[0], ("_id".to_string(), true, true));
        let (rows, all, some) = field_choices(&cols, &["a".to_string()]);
        assert!(!all && some);
        assert!(!rows[1].1);
        let (_, all, some) = field_choices(&cols, &["a".to_string(), "b".to_string()]);
        assert!(!all && !some);
        // `_id` in the hidden list is still shown (locked).
        assert!(field_choices(&cols, &["_id".to_string()]).0[0].1);
    }
}
