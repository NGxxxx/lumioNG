//! Right-click menus of the sidebar (session / database / collection rows) and of the saved queries,
//! shown in the shared grid menu popup ([`grid_menu::show`]) so every app context menu draws the same
//! section dividers. A row id `sess:<a>` runs `SessionsUi.menu-action(row, a)`, `docs:<a>` runs
//! `DocsUi.sidebar-action(row, a)`, `saved:<a>` runs `QueryUi.saved-action(id, a)`: the same callbacks
//! the former built-in `ContextMenuArea` menus called. UI thread.

use std::sync::Arc;

use slint::{ComponentHandle, Model};

use super::grid_menu::{self, menu_heading, menu_row};
use super::sessions::Sessions;
use crate::msg::msg;
use crate::{AppWindow, DocsUi, GridMenuRow, Msg, QueryUi, SessionsUi};

fn sep() -> GridMenuRow {
    menu_heading(Msg::default())
}

fn item(key: &str, id: &str) -> GridMenuRow {
    menu_row(msg(key, &[]), id, true)
}

/// Menu of a sidebar row: `kind` 0 session, 1 database, 2 collection (`NsRow.kind`); others none.
/// `gridfs`: a bucket's `.files` collection (collection rows only).
/// Sections: name / refresh · open / views · watch / compare · data · import / export · structure ·
/// destructive last.
pub fn ns_rows(kind: i32, gridfs: bool) -> Vec<GridMenuRow> {
    let gridfs_row = || gridfs.then(|| item("gridfs_open", "sess:gridfs"));
    match kind {
        0 => vec![
            item("menu_refresh", "sess:refresh"),
            item("session_reconnect_action", "sess:reconnect"),
            item("namespace_panel_menu_manage_sessions", "manage"),
            sep(),
            item("namespace_panel_menu_new_db", "docs:new-db"),
            item("namespace_panel_menu_new_aggregate", "new-aggregate"),
            sep(),
            item("menu_watch_changes", "sess:watch"),
            item("menu_compare", "sess:compare"),
            sep(),
            item("namespace_panel_menu_disconnect", "sess:disconnect"),
        ],
        1 => [
            vec![item("namespace_panel_menu_copy_name", "copy-name"), item("menu_refresh", "sess:refresh"), sep()],
            vec![item("palette_group_collections", "docs:collections"), item("dbdiag_open", "docs:diagram"), item("dbidx_check", "docs:indexcheck")],
            vec![item("namespace_panel_menu_new_aggregate", "new-aggregate"), sep()],
            vec![item("menu_watch_changes", "sess:watch"), item("menu_watch_queries", "sess:watch-queries"), sep()],
            vec![item("namespace_panel_menu_new_coll", "docs:new-coll"), item("namespace_panel_menu_import", "docs:import"), item("export_wizard_menu_export_db", "docs:export"), sep()],
            vec![item("namespace_panel_menu_drop_db", "docs:drop-db")],
        ]
        .concat(),
        2 => [
            vec![item("namespace_panel_menu_copy_name", "copy-name"), item("menu_refresh", "sess:refresh"), sep()],
            vec![item("view_indexes", "docs:indexes"), item("view_schema", "docs:schema"), item("view_info", "docs:info")],
            gridfs_row().into_iter().collect(),
            vec![item("namespace_panel_menu_new_aggregate", "new-aggregate"), sep()],
            vec![item("menu_watch_changes", "sess:watch"), item("menu_watch_queries", "sess:watch-queries"), item("menu_compare", "sess:compare"), sep()],
            vec![item("menu_new_document", "docs:insert"), item("bulk_dialog_title_update_filter", "docs:update-many"), sep()],
            vec![item("namespace_panel_menu_import", "docs:import"), item("namespace_panel_menu_export", "docs:export"), sep()],
            vec![item("namespace_panel_menu_rename", "docs:rename"), item("namespace_panel_menu_duplicate", "docs:duplicate"), sep()],
            vec![item("bulk_dialog_title_delete_filter", "docs:delete-many"), item("namespace_panel_menu_truncate", "docs:truncate"), item("namespace_panel_menu_drop_coll", "docs:drop-coll")],
        ]
        .concat(),
        _ => Vec::new(),
    }
}

/// Menu of a saved query (Open) or folder (New folder); Delete in its own last section.
pub fn saved_rows(folder: bool) -> Vec<GridMenuRow> {
    vec![
        if folder { item("saved_queries_menu_new_folder", "saved:new-folder") } else { item("saved_queries_menu_open", "saved:open") },
        item("saved_queries_menu_rename", "saved:rename"),
        sep(),
        item("saved_queries_menu_delete", "saved:delete"),
    ]
}

/// What a sidebar menu row copies with "Copy name": the database of a database row, else the label.
fn copy_name(kind: i32, db: &str, text: &str) -> String {
    (if kind == 1 { db } else { text }).to_string()
}

fn run_ns(ui: &AppWindow, row: i32, name: &str, id: &str) {
    if let Some(a) = id.strip_prefix("sess:") {
        ui.global::<SessionsUi>().invoke_menu_action(row, a.into());
    } else if let Some(a) = id.strip_prefix("docs:") {
        ui.global::<DocsUi>().invoke_sidebar_action(row, a.into());
    } else {
        match id {
            "new-aggregate" => ui.global::<QueryUi>().invoke_sidebar_new(row),
            "manage" => ui.global::<SessionsUi>().invoke_manage(),
            "copy-name" => ui.invoke_copy_text(name.into()),
            _ => {}
        }
    }
}

pub fn wire(ui: &AppWindow, sessions: &Arc<Sessions>) {
    let weak = ui.as_weak();
    let sessions = sessions.clone();
    ui.global::<SessionsUi>().on_context_menu(move |row, x, y| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(r) = ui.global::<SessionsUi>().get_rows().row_data(row.max(0) as usize) else { return };
        let mut rows = ns_rows(r.kind, r.gridfs);
        // The row's target now: rows move while the menu is open (lists arriving, reconnects).
        let Some(target) = sessions.row_target(row.max(0) as usize).filter(|_| !rows.is_empty()) else { return };
        grid_menu::gate_writes(&mut rows, sessions.session_info(&target.0).is_some_and(|i| i.read_only));
        let name = copy_name(r.kind, &r.db, &r.text);
        let w = ui.as_weak();
        let sessions = sessions.clone();
        grid_menu::show(&ui, rows, x, y, move |id| {
            let (Some(ui), Some(row)) = (w.upgrade(), sessions.row_of(&target)) else { return };
            run_ns(&ui, row as i32, &name, id);
        });
    });
    let weak = ui.as_weak();
    ui.global::<QueryUi>().on_saved_context_menu(move |sid, folder, x, y| {
        let Some(ui) = weak.upgrade() else { return };
        let w = ui.as_weak();
        grid_menu::show(&ui, saved_rows(folder), x, y, move |id| {
            if let (Some(ui), Some(a)) = (w.upgrade(), id.strip_prefix("saved:")) {
                ui.global::<QueryUi>().invoke_saved_action(sid, a.into());
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Row ids, with "|" for a divider.
    fn ids(rows: &[GridMenuRow]) -> Vec<String> {
        rows.iter().map(|r| if r.heading { "|".to_string() } else { r.id.to_string() }).collect()
    }

    #[test]
    fn session_menu_sections() {
        assert_eq!(
            ids(&ns_rows(0, false)),
            ["sess:refresh", "sess:reconnect", "manage", "|", "docs:new-db", "new-aggregate", "|", "sess:watch", "sess:compare", "|", "sess:disconnect"]
        );
    }

    #[test]
    fn database_menu_sections() {
        let expected = [
            "copy-name", "sess:refresh", "|", "docs:collections", "docs:diagram", "docs:indexcheck", "new-aggregate", "|", "sess:watch", "sess:watch-queries", "|", "docs:new-coll",
            "docs:import", "docs:export", "|", "docs:drop-db",
        ];
        assert_eq!(ids(&ns_rows(1, false)), expected);
        assert_eq!(ids(&ns_rows(1, true)), expected, "GridFS is a collection row's item");
    }

    #[test]
    fn collection_menu_sections_destructive_last() {
        let ids = ids(&ns_rows(2, true));
        assert_eq!(
            ids,
            [
                "copy-name", "sess:refresh", "|", "docs:indexes", "docs:schema", "docs:info", "sess:gridfs", "new-aggregate", "|", "sess:watch", "sess:watch-queries", "sess:compare", "|",
                "docs:insert", "docs:update-many", "|", "docs:import", "docs:export", "|", "docs:rename", "docs:duplicate", "|", "docs:delete-many", "docs:truncate", "docs:drop-coll",
            ]
        );
        assert!(!ns_rows(2, false).iter().any(|r| r.id == "sess:gridfs"));
    }

    #[test]
    fn every_item_is_enabled_and_labelled_and_dividers_are_bare() {
        for rows in [ns_rows(0, true), ns_rows(1, true), ns_rows(2, true), saved_rows(true), saved_rows(false)] {
            for r in rows {
                if r.heading {
                    assert!(r.label.key.is_empty() && r.label.arg.is_empty() && !r.enabled);
                } else {
                    assert!(r.enabled && !r.label.key.is_empty(), "{}", r.id);
                }
            }
        }
        assert!(ns_rows(3, false).is_empty() && ns_rows(5, false).is_empty());
    }

    #[test]
    fn saved_menu_sections() {
        assert_eq!(ids(&saved_rows(false)), ["saved:open", "saved:rename", "|", "saved:delete"]);
        assert_eq!(ids(&saved_rows(true)), ["saved:new-folder", "saved:rename", "|", "saved:delete"]);
    }

    #[test]
    fn copy_name_is_the_database_or_the_label() {
        assert_eq!(copy_name(1, "shop", "shop (3)"), "shop");
        assert_eq!(copy_name(2, "shop", "orders"), "orders");
    }
}
