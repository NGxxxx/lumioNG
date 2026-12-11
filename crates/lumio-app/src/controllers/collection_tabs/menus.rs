//! The grid row / header menus and the toolbar "More actions" menu, and their actions.

use std::collections::HashSet;
use std::sync::Arc;

use lumio_domain::docid::id_json;
use lumio_domain::filter::FilterOp;
use lumio_domain::ref_target::followable_value;
use lumio_domain::schema::get_by_path;
use lumio_domain::grid::SortKey;
use slint::ComponentHandle;

use crate::bridge::lock;
use crate::controllers::collection_edit::edit_seed;
use crate::controllers::collection_toolbar::{self as tb, HISTORY_KEY};
use crate::controllers::docs::bulk::BulkMode;
use crate::controllers::grid_bridge::{self as gb, View};
use crate::controllers::grid_menu::copy_children;
use crate::controllers::undo;
use crate::msg::msg;
use crate::{CollUi, GridMenuRow, Msg};

use super::*;

impl CollectionTabs {
    pub(super) fn copy(&self, text: String) {
        self.b.with_ui(|ui| {
            ui.invoke_copy_text(text.into());
            ui.set_status(msg("about_dialog_copied", &[]));
        });
    }

    pub(super) fn show_menu(&self, ctx: MenuCtx, rows: Vec<GridMenuRow>, x: f32, y: f32) {
        crate::controllers::grid_menu::release();
        lock(&self.st).menu = Some(ctx);
        self.b.with_ui(|ui| {
            let g = ui.global::<CollUi>();
            g.set_menu_filter_shown(false);
            crate::controllers::grid_menu::publish(&g, rows);
            g.set_menu_x(x);
            g.set_menu_y(y);
            ui.invoke_show_grid_menu();
        });
    }

    pub(super) fn open_row_menu(&self, id: u64, view: View, row: usize, path: Option<String>, x: f32, y: f32) {
        let selected = gb::target_docs(id, view).len().max(1);
        let has_path = path.is_some();
        let doc = gb::doc(id, row);
        let editable = path.as_deref().is_some_and(|p| edit_seed(p, doc.as_ref().and_then(|d| get_by_path(d, p))).is_some());
        let followable = path.as_deref().is_some_and(|p| followable_value(p, doc.as_ref().and_then(|d| get_by_path(d, p))).is_some());
        let can_undo = undo::get().is_some_and(|u| !u.is_empty());
        let linked = self.links.get().is_some();
        let has_id = doc.as_ref().and_then(id_json).is_some();
        let n = selected.to_string();
        // 0.6.0 `collectionMenu` items with its Copy / Export / Update / Delete submenus, in sections:
        // quick look / cell filters · open · edit · copy / export / update · delete last.
        let mut rows = [
            vec![menu_row(msg("peek_quick_look", &[]), "peek", true)],
            // 0.6.0 cell filters (one row only), right after Quick look.
            if selected == 1 {
                vec![
                    menu_row(msg("cell_filter_eq", &[]), "filter_eq", has_path),
                    menu_row(msg("cell_filter_ne", &[]), "filter_ne", has_path),
                    menu_row(msg("cell_filter_exists", &[]), "filter_exists", has_path),
                    menu_row(msg("cell_filter_empty", &[]), "filter_empty", has_path),
                    menu_heading(Msg::default()),
                ]
            } else {
                Vec::new()
            },
            vec![
                menu_row(msg("context_menu_open_document", &[]), "open", linked && selected == 1),
                menu_row(msg("menu_watch_document", &[]), "watch_doc", linked && selected == 1 && has_id),
                menu_row(msg("ref_follow", &[]), "follow", followable),
                menu_row(msg("context_menu_refresh", &[]), "refresh", true),
                menu_heading(Msg::default()),
                menu_row(msg("context_menu_edit_cell", &[]), "edit", editable),
                menu_row(msg("undo_last", &[]), "undo", can_undo),
                menu_row(msg("context_menu_new_document", &[]), "new_doc", linked),
                menu_row(msg("context_menu_duplicate_document", &[]), "duplicate", linked && selected == 1),
                menu_heading(Msg::default()),
            ],
            menu_sub(msg("context_menu_copy", &[]), copy_children(&n, has_path, has_id)),
            menu_sub(
                msg("context_menu_export", &[]),
                vec![
                    menu_row(msg("context_menu_export_selected", &[&n]), "export_sel", linked),
                    menu_row(msg("context_menu_export_all_filter", &[]), "export_filter", linked),
                ],
            ),
            menu_sub(
                msg("context_menu_update", &[]),
                vec![
                    menu_row(msg("context_menu_update_selected", &[&n]), "update_sel", linked),
                    menu_row(msg("context_menu_update_all_filter", &[]), "update_filter", linked),
                ],
            ),
            vec![menu_heading(Msg::default())],
            menu_sub(
                msg("context_menu_delete", &[]),
                vec![
                    menu_row(msg("context_menu_delete_selected", &[&n]), "delete", true),
                    menu_row(msg("context_menu_delete_all_filter", &[]), "delete_filter", linked),
                ],
            ),
        ]
        .concat();
        // 0.6.0 `collectionMenu`: the Tree view adds "Expand full depth" of the clicked document (after
        // Watch document).
        if view == View::Tree {
            let at = rows.iter().position(|r| r.id == "watch_doc").map_or(1, |i| i + 1);
            rows.insert(at, menu_row(msg("context_menu_expand_full_depth", &[]), "expand_full", true));
        }
        crate::controllers::grid_menu::gate_writes(&mut rows, self.tab_read_only(id));
        let cell = path.as_deref().zip(doc.as_ref()).and_then(|(p, d)| get_by_path(d, p).cloned());
        self.show_menu(MenuCtx { tab: id, view, row: Some(row), path, cell }, rows, x, y);
    }

    pub(super) fn open_header_menu(&self, id: u64, path: String, x: f32, y: f32) {
        let pinned = gb::table_layout(id).is_some_and(|l| l.pinned.contains(&path));
        let (sorted, hidden) = {
            let mut st = lock(&self.st);
            match st.tab(id) {
                Some(t) => (t.sort.iter().any(|k| k.path == path), t.saved.hidden.len()),
                None => return,
            }
        };
        // Sections: sort · copy · layout · presence filters.
        let mut rows = vec![
            menu_row(msg("col_menu_sort_asc", &[]), "sort_asc", true),
            menu_row(msg("col_menu_sort_desc", &[]), "sort_desc", true),
            menu_row(msg("col_menu_clear_sort", &[]), "sort_clear", sorted),
            menu_heading(Msg::default()),
            menu_row(msg("col_menu_copy_path", &[]), "copy_path", true),
            menu_heading(Msg::default()),
            if pinned { menu_row(msg("col_menu_unpin", &[]), "unpin", true) } else { menu_row(msg("col_menu_pin", &[]), "pin", true) },
            menu_row(msg("col_menu_hide", &[]), "hide", path != "_id"),
        ];
        if hidden > 0 {
            rows.push(menu_row(msg("app_grid_show_hidden", &[&hidden.to_string()]), "show_hidden", true));
        }
        rows.push(menu_row(msg("export_wizard_columns", &[]), "columns", true));
        rows.push(menu_row(msg("cmd_reset_layout", &[]), "reset_layout", true));
        // 0.6.0 `headerMenuItems` ends with the field's presence filters.
        rows.push(menu_heading(Msg::default()));
        rows.push(menu_row(msg("col_menu_exists", &[]), "col_exists", true));
        rows.push(menu_row(msg("col_menu_not_exists", &[]), "col_not_exists", true));
        self.show_menu(MenuCtx { tab: id, view: View::Table, row: None, path: Some(path), cell: None }, rows, x, y);
    }

    pub(super) fn menu_action(self: &Arc<Self>, action: &str) {
        let Some(ctx) = lock(&self.st).menu.clone() else { return };
        let id = ctx.tab;
        let path = ctx.path.clone().unwrap_or_default();
        let indexed = |prefix: &str| action.strip_prefix(prefix).and_then(|n| n.parse::<usize>().ok());
        if let Some(i) = indexed("hist:") {
            return self.apply_history(id, i);
        }
        if action.starts_with("ref") && self.ref_menu_action(action) {
            return;
        }
        if let Some(i) = indexed("col:") {
            return self.toggle_column(id, i);
        }
        match action {
            "hist_clear" => {
                if let Some(ns) = lock(&self.st).tab(id).map(|t| t.ns()) {
                    self.prefs.set(HISTORY_KEY, &tb::save_history(self.prefs.get(HISTORY_KEY).as_deref(), &ns, &[]));
                }
            }
            "copy_value" => {
                if let Some(text) = ctx.row.and_then(|r| gb::copy_value(id, r, &path)) {
                    self.copy(text);
                }
            }
            "copy_path" => self.copy(path),
            "edit" => {
                if let Some(row) = ctx.row {
                    self.begin_edit(id, row, &path);
                }
            }
            "expand_full" => {
                if let Some(row) = ctx.row {
                    gb::expand_full_depth(id, row);
                }
            }
            "peek" => {
                if let Some(row) = ctx.row {
                    self.open_peek(id, row, false);
                }
            }
            "follow" => {
                if let Some(row) = ctx.row {
                    let (x, y) = crate::controllers::grid_menu::anchor(&self.b.ui);
                    self.follow_ref(id, row, &path, x, y);
                }
            }
            "filter_eq" | "filter_ne" | "filter_exists" | "filter_empty" => {
                let op = match action {
                    "filter_eq" => FilterOp::Eq,
                    "filter_ne" => FilterOp::Ne,
                    "filter_exists" => FilterOp::Exists,
                    _ => FilterOp::Empty,
                };
                self.filter_by(id, &path, op, ctx.cell.as_ref());
            }
            "col_exists" => self.filter_by(id, &path, FilterOp::Exists, None),
            "col_not_exists" => self.filter_by(id, &path, FilterOp::NotExists, None),
            "undo" => self.undo_last(),
            "delete" => self.begin_delete(id, ctx.view),
            "open" => {
                if let Some(row) = ctx.row {
                    self.open_document(id, row);
                }
            }
            "duplicate" => {
                if let Some(row) = ctx.row {
                    self.duplicate_document(id, row);
                }
            }
            "watch_doc" => {
                if let Some(row) = ctx.row {
                    self.watch_document(id, row);
                }
            }
            "new_doc" => self.new_document(id),
            "export_sel" => self.export(id, Some((ctx.view, ctx.row))),
            "export_filter" => self.export(id, None),
            "update_sel" => self.bulk(id, BulkMode::Update, Some((ctx.view, ctx.row))),
            "update_filter" => self.bulk(id, BulkMode::Update, None),
            "delete_filter" => self.bulk(id, BulkMode::Delete, None),
            "import" => self.import(id),
            "indexes" | "schema" | "info" => self.admin(action),
            "columns" => {
                let (x, y) = crate::controllers::grid_menu::anchor(&self.b.ui);
                self.open_columns(id, x, y);
            }
            "reset_layout" => self.reset_layout(id),
            "copy_id" => {
                if let Some(text) = ctx.row.and_then(|r| gb::copy_id(id, r)) {
                    self.copy(text);
                }
            }
            "copy_json" => {
                self.copy(gb::copy_json(id, &target_rows(id, ctx.view, ctx.row)));
            }
            "copy_csv" => {
                self.copy(gb::copy_csv(id, &target_rows(id, ctx.view, ctx.row)));
            }
            "refresh" => self.load(id, true),
            "sort_asc" => self.set_sort(id, vec![SortKey::asc(path)]),
            "sort_desc" => self.set_sort(id, vec![SortKey::desc(path)]),
            "sort_clear" => {
                let keys = lock(&self.st).tab(id).map(|t| t.sort.iter().filter(|k| k.path != path).cloned().collect()).unwrap_or_default();
                self.set_sort(id, keys);
            }
            "pin" | "unpin" => gb::set_pinned(id, &path, action == "pin"),
            "hide" => {
                gb::set_hidden(id, &path, true);
                // Hidden columns are also left out by the server (0.6.0 projection).
                self.load(id, false);
            }
            "show_hidden" => {
                let hidden: HashSet<String> = gb::table_layout(id).map(|l| l.hidden.into_iter().collect()).unwrap_or_default();
                for p in &hidden {
                    gb::set_hidden(id, p, false);
                }
                self.load(id, false);
            }
            _ => {}
        }
    }

    /// The toolbar's "More actions" menu (0.6.0 Toolbar overflow + the sidebar's collection items).
    pub(super) fn open_more(&self, id: u64, x: f32, y: f32) {
        let linked = self.links.get().is_some();
        let mut rows = vec![
            menu_row(msg("menu_new_document", &[]), "new_doc", linked),
            menu_row(msg("bulk_dialog_title_update_filter", &[]), "update_filter", linked),
            menu_row(msg("bulk_dialog_title_delete_filter", &[]), "delete_filter", linked),
            menu_row(msg("namespace_panel_menu_import", &[]), "import", linked),
            menu_row(msg("namespace_panel_menu_export", &[]), "export_filter", linked),
            menu_heading(Msg::default()),
            menu_row(msg("view_indexes", &[]), "indexes", linked),
            menu_row(msg("view_schema", &[]), "schema", linked),
            menu_row(msg("view_info", &[]), "info", linked),
            menu_heading(Msg::default()),
            menu_row(msg("export_wizard_columns", &[]), "columns", true),
            menu_row(msg("cmd_reset_layout", &[]), "reset_layout", true),
        ];
        crate::controllers::grid_menu::gate_writes(&mut rows, self.tab_read_only(id));
        self.show_menu(MenuCtx { tab: id, view: View::Table, row: None, path: None, cell: None }, rows, x, y);
    }

    /// The tab's session refuses writes.
    fn tab_read_only(&self, id: u64) -> bool {
        let session = lock(&self.st).tab(id).map(|t| t.session.clone());
        session.is_some_and(|s| self.session_read_only(&s))
    }
}
