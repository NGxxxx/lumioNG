//! Which registry commands the panel header shows for each view. Port of `toolbarLayout.ts`.
//! Command ids are the legacy string ids (`"file.refresh"` …), see `commands`.
use crate::commands::CommandId;

/// The view the main panel is showing; the header's actions depend only on this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewKey {
    CollectionData,
    CollectionSchema,
    CollectionIndexes,
    CollectionInfo,
    Database,
    Host,
    Query,
    Document,
    Watch,
    Compare,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarStyle {
    Icon,
    Primary,
}

/// One header action: an icon button, the single filled primary button, or an item in the ⋯ menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolbarEntry {
    pub id: CommandId,
    pub style: ToolbarStyle,
    pub overflow: bool,
}

const fn icon(id: CommandId) -> ToolbarEntry {
    ToolbarEntry { id, style: ToolbarStyle::Icon, overflow: false }
}
const fn more(id: CommandId) -> ToolbarEntry {
    ToolbarEntry { id, style: ToolbarStyle::Icon, overflow: true }
}
const fn primary(id: CommandId) -> ToolbarEntry {
    ToolbarEntry { id, style: ToolbarStyle::Primary, overflow: false }
}

const COLLECTION_DATA: [ToolbarEntry; 10] = [
    icon("file.refresh"),
    icon("file.import"),
    icon("file.export"),
    icon("query.watch"),
    more("query.aggregate"),
    more("grid.focusFilter"),
    more("view.toggleWrap"),
    more("view.toggleSavedQueries"),
    more("view.resetLayout"),
    primary("file.newDocument"),
];
const REFRESH_ONLY: [ToolbarEntry; 1] = [icon("file.refresh")];
const DATABASE: [ToolbarEntry; 4] = [icon("file.refresh"), icon("file.import"), icon("query.watch"), more("file.newQuery")];
const HOST: [ToolbarEntry; 2] = [icon("file.refresh"), icon("query.watch")];
const DOCUMENT: [ToolbarEntry; 1] = [primary("query.save")];

/// Header actions for `view`, in display order (overflow entries render inside the ⋯ menu).
pub fn toolbar_for(view: ViewKey) -> &'static [ToolbarEntry] {
    match view {
        ViewKey::CollectionData => &COLLECTION_DATA,
        ViewKey::CollectionSchema | ViewKey::CollectionIndexes | ViewKey::CollectionInfo => &REFRESH_ONLY,
        ViewKey::Database => &DATABASE,
        ViewKey::Host => &HOST,
        // Run / Stop / Explain / Save live in the query tab's own title row.
        ViewKey::Query => &[],
        // The document form keeps its own Cancel button; Save is mirrored here as the primary action.
        ViewKey::Document => &DOCUMENT,
        // Record / Pause / Clear / Export live in the watch tab's own bar; Compare/Sync in the compare tab.
        ViewKey::Watch | ViewKey::Compare => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: ViewKey) -> Vec<&'static str> {
        toolbar_for(v).iter().map(|e| e.id).collect()
    }

    #[test]
    fn collection_data_view() {
        let entries = toolbar_for(ViewKey::CollectionData);
        assert_eq!(
            ids(ViewKey::CollectionData),
            [
                "file.refresh",
                "file.import",
                "file.export",
                "query.watch",
                "query.aggregate",
                "grid.focusFilter",
                "view.toggleWrap",
                "view.toggleSavedQueries",
                "view.resetLayout",
                "file.newDocument"
            ]
        );
        let primaries: Vec<_> = entries.iter().filter(|e| e.style == ToolbarStyle::Primary).map(|e| e.id).collect();
        assert_eq!(primaries, ["file.newDocument"]);
        let overflow: Vec<_> = entries.iter().filter(|e| e.overflow).map(|e| e.id).collect();
        assert_eq!(
            overflow,
            ["query.aggregate", "grid.focusFilter", "view.toggleWrap", "view.toggleSavedQueries", "view.resetLayout"]
        );
    }

    #[test]
    fn schema_indexes_info_refresh_host_watches() {
        for v in [ViewKey::CollectionSchema, ViewKey::CollectionIndexes, ViewKey::CollectionInfo] {
            assert_eq!(ids(v), ["file.refresh"]);
        }
        assert_eq!(ids(ViewKey::Host), ["file.refresh", "query.watch"]);
    }

    #[test]
    fn database_view() {
        assert_eq!(
            toolbar_for(ViewKey::Database),
            [icon("file.refresh"), icon("file.import"), icon("query.watch"), more("file.newQuery")]
        );
    }

    #[test]
    fn query_and_watch_have_no_actions() {
        assert!(toolbar_for(ViewKey::Query).is_empty());
        assert!(toolbar_for(ViewKey::Watch).is_empty());
    }

    #[test]
    fn document_save_is_primary() {
        assert_eq!(toolbar_for(ViewKey::Document), [primary("query.save")]);
    }
}
