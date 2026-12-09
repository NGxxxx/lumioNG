//! Links from the Data view to the document screens (form, bulk, export, import), the other collection
//! views and Watch.

use std::sync::Arc;

use lumio_domain::docid::id_json;

use crate::bridge::lock;
use crate::controllers::docs::bulk::BulkMode;
use crate::controllers::docs::Docs;
use crate::controllers::docs::export::{ColumnChoice, Scope as ExportScope};
use crate::controllers::grid_bridge::{self as gb, View};
use crate::msg::msg;

use super::*;

impl CollectionTabs {
    pub(super) fn docs(&self) -> Option<Arc<Docs>> {
        self.links.get().map(|(d, _)| d.clone())
    }

    /// `_id`s (canonical ExtJSON) of the rows a command applies to: the selection, else the clicked
    /// row. `None` (status shown) when one has no `_id`.
    pub(super) fn selected_ids(&self, id: u64, view: View, row: Option<usize>) -> Option<Vec<String>> {
        let ids: Option<Vec<String>> = target_rows(id, view, row).iter().map(|&r| gb::doc(id, r).as_ref().and_then(id_json)).collect();
        if ids.is_none() {
            self.status(msg("collection_view_selection_missing_id", &[]));
        }
        ids.filter(|v| !v.is_empty())
    }

    /// "Open document": the document form on the row (Save = replace).
    pub(super) fn open_document(&self, id: u64, row: usize) {
        let (Some(docs), Some((s, d, c)), Some(doc)) = (self.docs(), self.tab_target(id), gb::doc(id, row)) else { return };
        if id_json(&doc).is_none() {
            return self.status(msg("collection_view_no_id_update", &[]));
        }
        docs.request_document(&s, &d, &c, crate::controllers::nav::DocMode::Edit, Some(doc));
    }

    pub(super) fn duplicate_document(&self, id: u64, row: usize) {
        let (Some(docs), Some((s, d, c)), Some(doc)) = (self.docs(), self.tab_target(id), gb::doc(id, row)) else { return };
        docs.request_document(&s, &d, &c, crate::controllers::nav::DocMode::Insert, Some(doc));
    }

    pub(super) fn new_document(&self, id: u64) {
        let (Some(docs), Some((s, d, c))) = (self.docs(), self.tab_target(id)) else { return };
        docs.request_document(&s, &d, &c, crate::controllers::nav::DocMode::Insert, None);
    }

    /// "Watch changes to this document": a Watch tab on the row's `_id` (0.6.0 `documentPipeline`).
    pub(super) fn watch_document(&self, id: u64, row: usize) {
        let (Some(nav), Some((s, d, c))) = (self.nav(), self.tab_target(id)) else { return };
        let Some(id_text) = gb::doc(id, row).as_ref().and_then(id_json) else { return };
        nav.open_watch(Some(&s), Some(d), Some(c), Some(id_text), "changes");
    }

    /// Update / delete many: with `selection` the selected rows, else the tab's applied filter.
    pub(super) fn bulk(&self, id: u64, mode: BulkMode, selection: Option<(View, Option<usize>)>) {
        let (Some(docs), Some((s, d, c))) = (self.docs(), self.tab_target(id)) else { return };
        match selection {
            Some((view, row)) => {
                if let Some(ids) = self.selected_ids(id, view, row) {
                    docs.open_bulk_selection(&s, &d, &c, mode, &ids);
                }
            }
            None => {
                let filter = lock(&self.st).tab(id).map(|t| t.filter.clone()).unwrap_or_default();
                docs.open_bulk(&s, &d, &c, mode, if filter.is_empty() { "{}" } else { &filter });
            }
        }
    }

    /// Export with the tab's filter + sort (or the selected rows), offering the page's columns
    /// (hidden ones unticked) — 0.6.0 `exportRequest`.
    pub(super) fn export(&self, id: u64, selection: Option<(View, Option<usize>)>) {
        let (Some(docs), Some((s, d, c))) = (self.docs(), self.tab_target(id)) else { return };
        let Some((filter, sort, hidden, total)) = lock(&self.st).tab(id).map(|t| (t.filter.clone(), t.sort.clone(), t.saved.hidden.clone(), t.total)) else { return };
        let lang = self.b.ui.upgrade().map(|ui| ui.get_language_key().to_string()).unwrap_or_default();
        let (filter, sort, summary) = match selection {
            Some((view, row)) => {
                let Some(ids) = self.selected_ids(id, view, row) else { return };
                let n = ids.len().to_string();
                let key = if ids.len() == 1 { "export_dialog_summary_selection_one" } else { "export_dialog_summary_selection_many" };
                (lumio_domain::selection::id_in_filter(&ids), None, crate::msg::text_now(&lang, key, &[&n]))
            }
            None => {
                let filter = if filter.is_empty() { "{}".to_string() } else { filter };
                let ns = format!("{d}.{c}");
                let clipped = if filter.chars().count() > 120 { format!("{}…", filter.chars().take(120).collect::<String>()) } else { filter.clone() };
                let summary = match (filter == "{}", total == 1) {
                    (true, true) => crate::msg::text_now(&lang, "export_dialog_summary_all_one", &[&ns]),
                    (true, false) => crate::msg::text_now(&lang, "export_dialog_summary_all", &[&total.to_string(), &ns]),
                    (false, true) => crate::msg::text_now(&lang, "export_dialog_summary_filtered_one", &[&clipped]),
                    (false, false) => crate::msg::text_now(&lang, "export_dialog_summary_filtered", &[&total.to_string(), &clipped]),
                };
                (filter, lumio_domain::grid::build_sort(&sort), summary)
            }
        };
        let columns = gb::export_columns(id)
            .into_iter()
            .map(|col| ColumnChoice { visible: export_column_visible(&col.path, &hidden), path: col.path, ty: col.ty })
            .collect();
        docs.open_export_scoped(&s, ExportScope { db: d, coll: c, filter, sort, columns, summary });
    }

    pub(super) fn import(&self, id: u64) {
        let (Some(docs), Some((s, d, c))) = (self.docs(), self.tab_target(id)) else { return };
        docs.open_import(&s, &d, Some(&c));
    }

    /// ⋯ › Indexes / Schema / Info: that view of the collection page.
    pub(super) fn admin(&self, tab: &str) {
        if let (Some(nav), Some(v)) = (self.nav(), crate::controllers::nav::CollectionView::parse(tab)) {
            nav.show_collection_view(v);
        }
    }

}
