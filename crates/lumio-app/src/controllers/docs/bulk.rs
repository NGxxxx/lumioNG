//! Bulk update / delete many (port of `stores/collectionBulk.svelte.ts` + `BulkDialog.svelte`).
//! The dialog with its count is the plain confirmation; the gate only steps in when typing the name
//! is required (PROD, an unknown count, or an empty filter that matches every document).
//!
//! Unlike 0.6.0, opened from the sidebar the filter is typed in the dialog; the collection tab passes
//! its filter in.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use lumio_core::services::{mutation, query};
use lumio_core::state::AppState;
use lumio_domain::bulk::{is_empty_filter, parse_update_doc};
use lumio_domain::confirm_policy::{DestructiveOp, DestructiveTarget};
use lumio_domain::filter::parse_filter;
use slint::ComponentHandle;

use super::gate::{CountKind, Request};
use super::Docs;
use crate::bridge::lock;
use crate::msg::{error_msg, msg};
use crate::{AppWindow, BulkUi, Msg};

const COUNT_TIMEOUT_MS: u64 = 30_000;
/// The count taken as the dialog opens is kept short (the destructive gate's limit); Count retries
/// with [`COUNT_TIMEOUT_MS`].
const OPEN_COUNT_TIMEOUT_MS: u64 = super::gate::COUNT_TIMEOUT.as_millis() as u64;
/// Identifies the newest count: a late answer for another dialog or an edited filter is dropped.
static COUNT_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkMode {
    Update,
    Delete,
}

pub struct BulkState {
    session: String,
    db: String,
    coll: String,
    mode: BulkMode,
    /// `Some(filter)` for a selection (an `_id: {$in: …}` filter), else the typed filter is used.
    selection: Option<(String, usize)>,
    count: Option<u64>,
    count_failed: bool,
    counting: bool,
    /// [`COUNT_SEQ`] of the count in flight.
    count_seq: u64,
    running: bool,
}

fn grouped(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl Docs {
    /// Update / delete every document matching `filter` (any filter syntax the filter bar accepts).
    /// The match is counted at once (5 s limit), so Delete / Update can run without a separate
    /// Count click; editing the filter asks for a new count.
    pub fn open_bulk(self: &Arc<Self>, session: &str, db: &str, coll: &str, mode: BulkMode, filter: &str) {
        self.open_bulk_with(session, db, coll, mode, None);
        self.b.with_ui(|ui| ui.global::<BulkUi>().set_filter(filter.into()));
        self.bulk_count(OPEN_COUNT_TIMEOUT_MS);
    }

    /// Update / delete the selected documents (`id_jsons`: canonical ExtJSON of each `_id`).
    pub fn open_bulk_selection(self: &Arc<Self>, session: &str, db: &str, coll: &str, mode: BulkMode, id_jsons: &[String]) {
        let filter = lumio_domain::selection::id_in_filter(id_jsons);
        self.open_bulk_with(session, db, coll, mode, Some((filter, id_jsons.len())));
    }

    fn open_bulk_with(self: &Arc<Self>, session: &str, db: &str, coll: &str, mode: BulkMode, selection: Option<(String, usize)>) {
        let count = selection.as_ref().map(|(_, n)| *n as u64);
        *lock(&self.bulk) = Some(BulkState {
            session: session.into(),
            db: db.into(),
            coll: coll.into(),
            mode,
            selection,
            count,
            count_failed: false,
            counting: false,
            count_seq: 0,
            running: false,
        });
        self.b.with_ui(|ui| {
            let g = ui.global::<BulkUi>();
            g.set_update_text("".into());
            g.set_update_error(Msg::default());
            g.set_filter_error(Msg::default());
            g.set_result(Msg::default());
            g.set_error(Msg::default());
            self.push_bulk(ui);
            self.show(ui, "bulk");
        });
    }

    pub(super) fn wire_bulk(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<BulkUi>();
        let me = self.clone();
        g.on_count_now(move || me.bulk_count(COUNT_TIMEOUT_MS));
        let me = self.clone();
        g.on_run(move || me.bulk_run());
        let me = self.clone();
        g.on_close(move || {
            let running = lock(&me.bulk).as_ref().is_some_and(|b| b.running);
            if !running {
                *lock(&me.bulk) = None;
                me.b.with_ui(|ui| me.show(ui, ""));
            }
        });
        // A changed filter invalidates the count.
        let me = self.clone();
        g.on_filter_changed(move || {
            if let Some(b) = lock(&me.bulk).as_mut().filter(|b| b.selection.is_none()) {
                b.count = None;
                b.count_failed = false;
                b.counting = false;
                b.count_seq = 0;
            }
            me.b.with_ui(|ui| me.push_bulk(ui));
        });
    }

    /// The filter to run with, or the error shown under the filter field.
    fn bulk_filter(&self, ui: &AppWindow) -> Option<String> {
        let st = lock(&self.bulk);
        let b = st.as_ref()?;
        if let Some((f, _)) = &b.selection {
            return Some(f.clone());
        }
        let g = ui.global::<BulkUi>();
        match parse_filter(&g.get_filter()) {
            Ok(f) => {
                g.set_filter_error(Msg::default());
                Some(f)
            }
            Err(e) => {
                g.set_filter_error(msg(e, &[]));
                None
            }
        }
    }

    fn bulk_count(self: &Arc<Self>, timeout_ms: u64) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let Some(filter) = self.bulk_filter(&ui) else { return };
        let seq = COUNT_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        let target = {
            let mut st = lock(&self.bulk);
            let Some(b) = st.as_mut() else { return };
            b.counting = true;
            b.count_seq = seq;
            (b.session.clone(), b.db.clone(), b.coll.clone())
        };
        let g = ui.global::<BulkUi>();
        g.set_error(Msg::default());
        g.set_result(Msg::default());
        self.push_bulk(&ui);
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run(
            async move { query::count_documents(target.0, target.1, target.2, Some(filter), Some(timeout_ms), core.state::<AppState>()).await },
            move |ui, res| {
                {
                    let mut st = lock(&me.bulk);
                    let Some(b) = st.as_mut().filter(|b| b.count_seq == seq) else { return };
                    b.counting = false;
                    match &res {
                        Ok(n) => {
                            b.count = Some(*n);
                            b.count_failed = false;
                        }
                        Err(_) => {
                            b.count = None;
                            b.count_failed = true;
                        }
                    }
                }
                if let Err(e) = res {
                    ui.global::<BulkUi>().set_error(error_msg(&e));
                }
                me.push_bulk(ui);
            },
        );
    }

    fn bulk_run(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<BulkUi>();
        let (mode, selection) = match lock(&self.bulk).as_ref() {
            Some(b) if !b.running => (b.mode, b.selection.is_some()),
            _ => return,
        };
        // Validate the update before asking anyone to type a name.
        let update = if mode == BulkMode::Update {
            match parse_update_doc(&g.get_update_text()) {
                Ok(u) => {
                    g.set_update_error(Msg::default());
                    Some(u)
                }
                Err(e) => {
                    g.set_update_error(msg(e, &[]));
                    return;
                }
            }
        } else {
            None
        };
        let Some(filter) = self.bulk_filter(&ui) else { return };
        let all = !selection && is_empty_filter(&filter);
        let (session, db, coll, count) = {
            let st = lock(&self.bulk);
            let Some(b) = st.as_ref() else { return };
            (b.session.clone(), b.db.clone(), b.coll.clone(), b.count)
        };
        let op = if mode == BulkMode::Delete { DestructiveOp::DeleteMany } else { DestructiveOp::UpdateMany };
        let target = DestructiveTarget { db: db.clone(), coll: Some(coll.clone()), ..Default::default() };
        let mut req = Request::new(op, target, self.env_of(&session));
        req.count = count;
        req.force_type = all;
        req.skip_confirm = true;
        req.count_kind = CountKind::Match;
        let me = self.clone();
        self.gate.request(req, Box::new(move |ui| me.bulk_perform(ui, session, db, coll, filter, update, all)));
    }

    #[allow(clippy::too_many_arguments)]
    fn bulk_perform(self: &Arc<Self>, ui: &AppWindow, session: String, db: String, coll: String, filter: String, update: Option<String>, all: bool) {
        {
            let mut st = lock(&self.bulk);
            let Some(b) = st.as_mut() else { return };
            b.running = true;
        }
        let g = ui.global::<BulkUi>();
        g.set_error(Msg::default());
        g.set_result(Msg::default());
        self.push_bulk(ui);
        let core = self.b.core.clone();
        let me = self.clone();
        let (s, d, c) = (session.clone(), db.clone(), coll.clone());
        self.b.run(
            async move {
                let state = core.state::<AppState>();
                match update {
                    Some(u) => mutation::update_many(s, d, c, Some(filter), u, all, state)
                        .await
                        .map(|r| msg("collection_view_bulk_updated", &[&r.modified.to_string(), &r.matched.to_string()])),
                    None => mutation::delete_many(s, d, c, Some(filter), all, state).await.map(|n| msg("collection_view_bulk_deleted", &[&n.to_string()])),
                }
            },
            move |ui, res| {
                {
                    let mut st = lock(&me.bulk);
                    if let Some(b) = st.as_mut() {
                        b.running = false;
                        if b.selection.is_none() {
                            b.count = None;
                        }
                    }
                }
                let g = ui.global::<BulkUi>();
                match res {
                    Ok(m) => {
                        g.set_result(m);
                        me.changed(ui, &session, &db, &coll);
                    }
                    Err(e) => g.set_error(error_msg(&e)),
                }
                me.push_bulk(ui);
            },
        );
    }

    fn push_bulk(&self, ui: &AppWindow) {
        let st = lock(&self.bulk);
        let Some(b) = st.as_ref() else { return };
        let g = ui.global::<BulkUi>();
        g.set_ns(format!("{}.{}", b.db, b.coll).into());
        g.set_mode(if b.mode == BulkMode::Update { "update" } else { "delete" }.into());
        g.set_scope(if b.selection.is_some() { "selection" } else { "filter" }.into());
        g.set_selection_count(b.selection.as_ref().map_or(0, |(_, n)| *n as i32));
        g.set_count(b.count.map(grouped).unwrap_or_default().into());
        g.set_count_failed(b.count_failed);
        g.set_counting(b.counting);
        g.set_running(b.running);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn counts_are_grouped_by_thousands() {
        assert_eq!(super::grouped(0), "0");
        assert_eq!(super::grouped(999), "999");
        assert_eq!(super::grouped(1000), "1,000");
        assert_eq!(super::grouped(1234567), "1,234,567");
    }
}
