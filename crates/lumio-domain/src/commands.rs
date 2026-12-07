//! The command registry's static data: every command id, default shortcuts (HeidiSQL-mapped),
//! the shortcut sheet's sections and grid key aliases. Port of `commands.ts`. Command ids stay the
//! legacy strings (`"file.refresh"` …) — they are persisted in prefs and used as message keys.

/// A command id (one of [`ALL_COMMANDS`]).
pub type CommandId = &'static str;

/// Every command id, in the legacy declaration order.
pub const ALL_COMMANDS: [CommandId; 72] = [
    "file.sessionManager",
    "file.refresh",
    "file.newQuery",
    "file.newDocument",
    "file.import",
    "file.export",
    "file.quit",
    "query.run",
    "query.runSelection",
    "query.stop",
    "query.explain",
    "query.aggregate",
    "query.watch",
    "query.save",
    "query.history",
    "goto.nextTab",
    "goto.prevTab",
    "goto.host",
    "goto.database",
    "goto.data",
    "goto.schema",
    "view.closeWorkTab",
    "view.resetToDefault",
    "view.resetLayout",
    "view.commandPalette",
    "view.toggleLog",
    "view.toggleWrap",
    "view.toggleSavedQueries",
    "help.about",
    "help.exportDiagnostics",
    "help.mongoshCompat",
    "tools.mcpSettings",
    "tools.auditLog",
    "tools.exportSettings",
    "tools.importSettings",
    "edit.undo",
    "grid.newDocument",
    "grid.duplicateDocument",
    "grid.editDocument",
    "grid.deleteDocument",
    "grid.commitEdit",
    "grid.cancelEdit",
    "grid.selectAll",
    "grid.invertSelection",
    "grid.copySelected",
    "grid.focusFilter",
    "grid.cursorDown",
    "grid.cursorUp",
    "grid.extendDown",
    "grid.extendUp",
    "grid.first",
    "grid.last",
    "grid.pageUp",
    "grid.pageDown",
    "grid.prevPage",
    "grid.nextPage",
    "grid.toggleRow",
    "grid.peek",
    "grid.peekEdit",
    "grid.followRef",
    "grid.clearOrClose",
    "grid.slashFilter",
    "help.shortcuts",
    "editor.run",
    "editor.runSelection",
    "editor.explain",
    "editor.format",
    "editor.clear",
    "editor.find",
    "editor.replace",
    "editor.findNext",
    "editor.toggleComment",
];

/// Default shortcuts; commands with no sensible default (`file.sessionManager`, `file.quit`,
/// `view.resetToDefault`…) are intentionally absent.
pub const SHORTCUTS: [(CommandId, &str); 59] = [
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
    // Grid navigation: handled by ResultGrid while it has focus (never by the global dispatcher,
    // which only runs ids present in the page's command registry).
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

/// The default shortcut of `id`.
pub fn shortcut(id: &str) -> Option<&'static str> {
    SHORTCUTS.iter().find(|(c, _)| *c == id).map(|(_, k)| *k)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandGroup {
    General,
    Navigation,
    Grid,
    Editor,
}

/// Sections of the shortcut sheet; together they list every id in [`SHORTCUTS`] exactly once.
pub const COMMAND_GROUPS: [(CommandGroup, &[CommandId]); 4] = [
    (
        CommandGroup::General,
        &[
            "view.commandPalette",
            "help.shortcuts",
            "help.about",
            "file.refresh",
            "file.newQuery",
            "file.newDocument",
            "file.import",
            "file.export",
            "query.run",
            "query.runSelection",
            "query.stop",
            "query.explain",
            "query.aggregate",
            "query.watch",
            "query.save",
            "query.history",
            "view.closeWorkTab",
            "edit.undo",
        ],
    ),
    (
        CommandGroup::Navigation,
        &[
            "goto.host",
            "goto.database",
            "goto.data",
            "goto.schema",
            "goto.nextTab",
            "goto.prevTab",
        ],
    ),
    (
        CommandGroup::Grid,
        &[
            "grid.cursorDown",
            "grid.cursorUp",
            "grid.extendDown",
            "grid.extendUp",
            "grid.first",
            "grid.last",
            "grid.pageUp",
            "grid.pageDown",
            "grid.prevPage",
            "grid.nextPage",
            "grid.toggleRow",
            "grid.peek",
            "grid.peekEdit",
            "grid.followRef",
            "grid.clearOrClose",
            "grid.slashFilter",
            "grid.focusFilter",
            "grid.selectAll",
            "grid.invertSelection",
            "grid.copySelected",
            "grid.newDocument",
            "grid.duplicateDocument",
            "grid.editDocument",
            "grid.deleteDocument",
            "grid.commitEdit",
            "grid.cancelEdit",
        ],
    ),
    (
        CommandGroup::Editor,
        &[
            "editor.run",
            "editor.runSelection",
            "editor.explain",
            "editor.format",
            "editor.clear",
            "editor.find",
            "editor.replace",
            "editor.findNext",
            "editor.toggleComment",
        ],
    ),
];

/// Extra keys that do the same as a command's primary shortcut (shown together in the sheet).
pub const GRID_ALIASES: [(CommandId, &[&str]); 2] = [("grid.cursorDown", &["j"]), ("grid.cursorUp", &["k"])];

/// Aliases of `id` (empty when none).
pub fn grid_aliases(id: &str) -> &'static [&'static str] {
    GRID_ALIASES.iter().find(|(c, _)| *c == id).map_or(&[], |(_, a)| a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn reuses_mod_f_across_grid_and_editor() {
        assert_eq!(shortcut("grid.focusFilter"), Some("Mod+F"));
        assert_eq!(shortcut("editor.find"), Some("Mod+F"));
    }

    #[test]
    fn shortcut_less_menu_commands() {
        assert_eq!(shortcut("file.sessionManager"), None);
        assert_eq!(shortcut("file.quit"), None);
        assert_eq!(shortcut("view.resetToDefault"), None);
        for id in ["file.sessionManager", "file.quit", "view.resetToDefault"] {
            assert!(ALL_COMMANDS.contains(&id));
        }
    }

    #[test]
    fn palette_is_mod_k() {
        assert_eq!(shortcut("view.commandPalette"), Some("Mod+K"));
    }

    #[test]
    fn destination_shortcuts() {
        assert_eq!(shortcut("goto.host"), Some("Mod+1"));
        assert_eq!(shortcut("goto.database"), Some("Mod+2"));
        assert_eq!(shortcut("goto.data"), Some("Mod+3"));
        assert_eq!(shortcut("goto.schema"), Some("Mod+4"));
    }

    #[test]
    fn grid_navigation_keys_and_aliases() {
        assert_eq!(shortcut("grid.cursorDown"), Some("ArrowDown"));
        assert_eq!(shortcut("grid.cursorUp"), Some("ArrowUp"));
        assert_eq!(grid_aliases("grid.cursorDown"), ["j"]);
        assert_eq!(grid_aliases("grid.cursorUp"), ["k"]);
        assert_eq!(shortcut("grid.extendDown"), Some("Shift+ArrowDown"));
        assert_eq!(shortcut("grid.toggleRow"), Some("x"));
        assert_eq!(shortcut("grid.peek"), Some("Space"));
        assert_eq!(shortcut("grid.peekEdit"), Some("e"));
        assert_eq!(shortcut("grid.prevPage"), Some("["));
        assert_eq!(shortcut("grid.nextPage"), Some("]"));
        assert_eq!(shortcut("grid.slashFilter"), Some("/"));
        assert_eq!(shortcut("help.shortcuts"), Some("?"));
    }

    #[test]
    fn groups_list_every_shortcut_once() {
        let listed: Vec<&str> = COMMAND_GROUPS.iter().flat_map(|(_, ids)| ids.iter().copied()).collect();
        assert_eq!(listed.iter().collect::<HashSet<_>>().len(), listed.len());
        let mut a = listed.clone();
        a.sort_unstable();
        let mut b: Vec<&str> = SHORTCUTS.iter().map(|(c, _)| *c).collect();
        b.sort_unstable();
        assert_eq!(a, b);
        assert_eq!(
            COMMAND_GROUPS.iter().map(|(g, _)| *g).collect::<Vec<_>>(),
            [CommandGroup::General, CommandGroup::Navigation, CommandGroup::Grid, CommandGroup::Editor]
        );
    }

    #[test]
    fn every_shortcut_names_a_known_command() {
        assert!(SHORTCUTS.iter().all(|(c, _)| ALL_COMMANDS.contains(c)));
        assert_eq!(ALL_COMMANDS.iter().collect::<HashSet<_>>().len(), ALL_COMMANDS.len());
    }
}
