//! Default keyboard shortcuts and their display (port of `legacy/web/src/lib/domain/commands.ts`
//! `SHORTCUTS` / `COMMAND_GROUPS` / `GRID_ALIASES`, `shortcuts.ts` `formatCombo`, and the label map of
//! `components/commandLabels.ts`). Pure. Key matching itself is done by Slint (`@keys` on menu items
//! and `KeyBinding`s), which maps Control to ⌘ on macOS exactly like the legacy `Mod`.

/// Cmd on macOS, Ctrl elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Mac,
    Other,
}

impl Platform {
    pub fn current() -> Platform {
        if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Other
        }
    }
}

/// `(command id, default combo)`; commands without a sensible default are absent.
pub const SHORTCUTS: &[(&str, &str)] = &[
    ("file.refresh", "F5"),
    ("file.newQuery", "Mod+T"),
    ("file.newDocument", "Mod+Alt+N"),
    ("file.import", "Mod+Alt+I"),
    ("file.export", "Mod+Alt+E"),
    ("query.run", "F9"),
    ("query.runSelection", "Mod+F9"),
    ("query.stop", "Escape"),
    ("query.explain", "Mod+Shift+F9"),
    ("query.aggregate", "Mod+Alt+A"),
    ("query.watch", "Mod+Alt+W"),
    ("query.save", "Mod+S"),
    ("query.history", "Mod+Shift+H"),
    ("goto.nextTab", "Mod+Tab"),
    ("goto.prevTab", "Mod+Shift+Tab"),
    ("goto.host", "Mod+1"),
    ("goto.database", "Mod+2"),
    ("goto.data", "Mod+3"),
    ("goto.schema", "Mod+4"),
    ("view.closeWorkTab", "Mod+F4"),
    ("view.commandPalette", "Mod+K"),
    ("help.about", "F1"),
    ("edit.undo", "Mod+Z"),
    ("grid.newDocument", "Insert"),
    ("grid.duplicateDocument", "Mod+Insert"),
    ("grid.editDocument", "F2"),
    ("grid.deleteDocument", "Mod+Delete"),
    ("grid.commitEdit", "Mod+Enter"),
    ("grid.cancelEdit", "Escape"),
    ("grid.selectAll", "Mod+A"),
    ("grid.invertSelection", "Mod+I"),
    ("grid.copySelected", "Mod+C"),
    ("grid.focusFilter", "Mod+F"),
    ("grid.cursorDown", "ArrowDown"),
    ("grid.cursorUp", "ArrowUp"),
    ("grid.extendDown", "Shift+ArrowDown"),
    ("grid.extendUp", "Shift+ArrowUp"),
    ("grid.first", "Home"),
    ("grid.last", "End"),
    ("grid.pageUp", "PageUp"),
    ("grid.pageDown", "PageDown"),
    ("grid.prevPage", "["),
    ("grid.nextPage", "]"),
    ("grid.toggleRow", "x"),
    ("grid.peek", "Space"),
    ("grid.peekEdit", "e"),
    ("grid.followRef", "g"),
    ("grid.clearOrClose", "Escape"),
    ("grid.slashFilter", "/"),
    ("help.shortcuts", "?"),
    ("editor.run", "F9"),
    ("editor.runSelection", "Mod+F9"),
    ("editor.explain", "Mod+Shift+F9"),
    ("editor.format", "Mod+F8"),
    ("editor.clear", "Mod+W"),
    ("editor.find", "Mod+F"),
    ("editor.replace", "Mod+R"),
    ("editor.findNext", "F3"),
    ("editor.toggleComment", "Mod+/"),
];

/// Sections of the shortcut sheet; together they list every id of [`SHORTCUTS`] exactly once.
pub const COMMAND_GROUPS: &[(&str, &[&str])] = &[
    (
        "general",
        &[
            "view.commandPalette", "help.shortcuts", "help.about", "file.refresh", "file.newQuery", "file.newDocument", "file.import",
            "file.export", "query.run", "query.runSelection", "query.stop", "query.explain", "query.aggregate", "query.watch",
            "query.save", "query.history", "view.closeWorkTab", "edit.undo",
        ],
    ),
    ("navigation", &["goto.host", "goto.database", "goto.data", "goto.schema", "goto.nextTab", "goto.prevTab"]),
    (
        "grid",
        &[
            "grid.cursorDown", "grid.cursorUp", "grid.extendDown", "grid.extendUp", "grid.first", "grid.last", "grid.pageUp",
            "grid.pageDown", "grid.prevPage", "grid.nextPage", "grid.toggleRow", "grid.peek", "grid.peekEdit", "grid.followRef",
            "grid.clearOrClose", "grid.slashFilter", "grid.focusFilter", "grid.selectAll", "grid.invertSelection", "grid.copySelected",
            "grid.newDocument", "grid.duplicateDocument", "grid.editDocument", "grid.deleteDocument", "grid.commitEdit", "grid.cancelEdit",
        ],
    ),
    (
        "editor",
        &[
            "editor.run", "editor.runSelection", "editor.explain", "editor.format", "editor.clear", "editor.find", "editor.replace",
            "editor.findNext", "editor.toggleComment",
        ],
    ),
];

/// Extra keys doing the same as a command's primary shortcut.
pub const GRID_ALIASES: &[(&str, &[&str])] = &[("grid.cursorDown", &["j"]), ("grid.cursorUp", &["k"])];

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

pub fn shortcut(id: &str) -> Option<&'static str> {
    SHORTCUTS.iter().find(|(i, _)| *i == id).map(|(_, c)| *c)
}

fn display_key(key: &str) -> String {
    match key.to_lowercase().as_str() {
        "delete" => "Del".into(),
        "insert" => "Ins".into(),
        "escape" => "Esc".into(),
        "enter" => "Enter".into(),
        "tab" => "Tab".into(),
        "arrowup" => "↑".into(),
        "arrowdown" => "↓".into(),
        "arrowleft" => "←".into(),
        "arrowright" => "→".into(),
        _ if key.chars().count() == 1 => key.to_uppercase(),
        _ => key.into(),
    }
}

/// Display string for a combo: `"Mod+S"` → `"Ctrl+S"` (Windows / Linux) or `"⌘S"` (macOS).
pub fn format_combo(combo: &str, platform: Platform) -> String {
    let mac = platform == Platform::Mac;
    // "Mod+/" splits into ["Mod", "/"]; a lone "+" key is not used by any default.
    let parts: Vec<&str> = combo.split('+').collect();
    let (key, mods) = parts.split_last().map(|(k, m)| (*k, m)).unwrap_or((combo, &[]));
    let mut out: Vec<String> = mods
        .iter()
        .map(|m| {
            match (*m, mac) {
                ("Mod", true) | ("Meta", true) => "⌘",
                ("Mod", false) => "Ctrl",
                ("Shift", true) => "⇧",
                ("Alt", true) => "⌥",
                ("Meta", false) => "Win",
                (other, _) => other,
            }
            .to_string()
        })
        .collect();
    out.push(display_key(key));
    out.join(if mac { "" } else { "+" })
}

/// Rows of the shortcut sheet: `(group, [(label key, display keys)])`.
pub fn sheet(platform: Platform) -> Vec<(&'static str, Vec<(&'static str, String)>)> {
    COMMAND_GROUPS
        .iter()
        .map(|(group, ids)| {
            let rows = ids
                .iter()
                .map(|id| {
                    let mut combos: Vec<String> = shortcut(id).into_iter().map(|c| format_combo(c, platform)).collect();
                    if let Some((_, aliases)) = GRID_ALIASES.iter().find(|(i, _)| i == id) {
                        combos.extend(aliases.iter().map(|a| format_combo(a, platform)));
                    }
                    (label_key(id), combos.join(" / "))
                })
                .collect();
            (*group, rows)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn groups_list_every_shortcut_exactly_once_and_every_command_has_a_label() {
        let mut seen = HashSet::new();
        for (_, ids) in COMMAND_GROUPS {
            for id in *ids {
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
