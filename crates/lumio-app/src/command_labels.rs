//! Command labels and the shortcut sheet. The command ids, default shortcuts, sheet groups and combo
//! formatting are `lumio_domain::{commands, shortcuts}`; what stays here is UI-only: which message
//! key labels a command (legacy `components/commandLabels.ts`) and the current platform.
//! Key matching itself is done by Slint (`@keys` on menu items), which maps Control to ⌘ on macOS
//! exactly like the legacy `Mod`.

use lumio_domain::commands::{grid_aliases, shortcut, CommandGroup, COMMAND_GROUPS};
use lumio_domain::shortcuts::{format_combo, Platform};

/// Cmd on macOS, Ctrl elsewhere.
pub fn current_platform() -> Platform {
    if cfg!(target_os = "macos") {
        Platform::Mac
    } else {
        Platform::Other
    }
}

/// Suffix of a sheet group's title key (`shortcuts_group_<suffix>`).
pub fn group_key(g: CommandGroup) -> &'static str {
    match g {
        CommandGroup::General => "general",
        CommandGroup::Navigation => "navigation",
        CommandGroup::Grid => "grid",
        CommandGroup::Editor => "editor",
    }
}

/// Rows of the shortcut sheet: `(group, [(label key, display keys)])`; aliases join the primary key.
pub fn sheet(platform: Platform) -> Vec<(&'static str, Vec<(&'static str, String)>)> {
    COMMAND_GROUPS
        .iter()
        .map(|(group, ids)| {
            let rows = ids
                .iter()
                .map(|id| {
                    let mut combos: Vec<String> = shortcut(id).into_iter().map(|c| format_combo(c, platform)).collect();
                    combos.extend(grid_aliases(id).iter().map(|a| format_combo(a, platform)));
                    (label_key(id), combos.join(" / "))
                })
                .collect();
            (group_key(*group), rows)
        })
        .collect()
}

/// The message key of a command's display label (legacy `commandLabels.ts`).
pub fn label_key(id: &str) -> &'static str {
    match id {
        "file.sessionManager" => "menu_session_manager",
        "file.refresh" => "menu_refresh",
        "file.newQuery" => "tab_bar_new_query",
        "file.newDocument" | "grid.newDocument" => "menu_new_document",
        "file.import" => "menu_import",
        "file.export" => "menu_export",
        "file.quit" => "menu_quit",
        "query.run" | "editor.run" => "menu_run_query",
        "query.runSelection" | "editor.runSelection" => "menu_run_selection",
        "query.stop" => "menu_stop",
        "query.explain" | "editor.explain" => "menu_explain",
        "query.aggregate" => "menu_aggregate",
        "query.watch" => "menu_watch_changes",
        "query.save" => "menu_save_query",
        "query.history" => "cmd_query_history",
        "goto.nextTab" => "menu_next_tab",
        "goto.prevTab" => "menu_previous_tab",
        "goto.host" => "nav_overview",
        "goto.database" => "palette_group_databases",
        "goto.data" => "view_data",
        "goto.schema" => "view_schema",
        "view.closeWorkTab" => "cmd_close_tab",
        "view.commandPalette" => "palette_title",
        "help.about" => "menu_about",
        "help.shortcuts" => "shortcuts_title",
        "edit.undo" => "undo_last",
        "grid.duplicateDocument" => "cmd_grid_duplicate",
        "grid.editDocument" => "toolbar_edit_document",
        "grid.deleteDocument" => "toolbar_delete_document",
        "grid.commitEdit" => "cmd_grid_commit_edit",
        "grid.cancelEdit" => "cmd_grid_cancel_edit",
        "grid.selectAll" => "cmd_grid_select_all",
        "grid.invertSelection" => "cmd_grid_invert_selection",
        "grid.copySelected" => "cmd_grid_copy_selected",
        "grid.focusFilter" | "grid.slashFilter" => "toolbar_find_title",
        "grid.cursorDown" => "cmd_grid_cursor_down",
        "grid.cursorUp" => "cmd_grid_cursor_up",
        "grid.extendDown" => "cmd_grid_extend_down",
        "grid.extendUp" => "cmd_grid_extend_up",
        "grid.first" => "cmd_grid_first",
        "grid.last" => "cmd_grid_last",
        "grid.pageUp" => "cmd_grid_page_up",
        "grid.pageDown" => "cmd_grid_page_down",
        "grid.prevPage" => "cmd_grid_prev_page",
        "grid.nextPage" => "cmd_grid_next_page",
        "grid.toggleRow" => "cmd_grid_toggle_row",
        "grid.peek" => "peek_quick_look",
        "grid.peekEdit" => "cmd_grid_peek_edit",
        "grid.followRef" => "cmd_grid_follow_ref",
        "grid.clearOrClose" => "cmd_grid_clear_or_close",
        "editor.format" => "cmd_editor_format",
        "editor.clear" => "cmd_editor_clear",
        "editor.find" => "cmd_editor_find",
        "editor.replace" => "cmd_editor_replace",
        "editor.findNext" => "cmd_editor_find_next",
        "editor.toggleComment" => "cmd_editor_toggle_comment",
        _ => "",
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use lumio_domain::commands::SHORTCUTS;
    use std::collections::HashSet;

    #[test]
    fn groups_list_every_shortcut_exactly_once_and_every_command_has_a_label() {
        let mut seen = HashSet::new();
        for (_, ids) in COMMAND_GROUPS {
            for id in ids.iter() {
                assert!(seen.insert(*id), "{id} twice");
                assert!(!label_key(id).is_empty(), "{id} has no label");
            }
        }
        let all: HashSet<&str> = SHORTCUTS.iter().map(|(i, _)| *i).collect();
        assert_eq!(seen, all);
    }

    #[test]
    fn combos_display_per_platform() {
        assert_eq!(format_combo("Mod+S", Platform::Other), "Ctrl+S");
        assert_eq!(format_combo("Mod+S", Platform::Mac), "⌘S");
        assert_eq!(format_combo("Mod+Shift+F9", Platform::Mac), "⌘⇧F9");
        assert_eq!(format_combo("Mod+Delete", Platform::Other), "Ctrl+Del");
        assert_eq!(format_combo("Shift+ArrowDown", Platform::Other), "Shift+↓");
        assert_eq!(format_combo("x", Platform::Other), "X");
        assert_eq!(format_combo("Mod+/", Platform::Other), "Ctrl+/");
    }

    #[test]
    fn the_sheet_joins_aliases() {
        let s = sheet(Platform::Other);
        let grid = &s.iter().find(|(g, _)| *g == "grid").unwrap().1;
        assert_eq!(grid[0], ("cmd_grid_cursor_down", "↓ / J".to_string()));
    }
}
