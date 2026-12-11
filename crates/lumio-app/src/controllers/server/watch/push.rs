//! Pushing the shown Watch tab to the window (event / query tables and the detail panes).

use std::rc::Rc;

use lumio_domain::change_events::{event_changes, event_summary, matches_filter, BeforeSource, ChangeEvent, ChangeOp, CHANGE_OPS};
use lumio_domain::compare::format_key;
use lumio_domain::doc_diff::ChangeKind;
use lumio_domain::profile_entries::{format_millis, index_hint, matches_query_filter, query_statement, IndexHint, QueryEntry, QueryFilter, QUERY_KINDS};
use lumio_domain::stats::format_count;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::bridge::lock;
use crate::controllers::server::host::row;
use crate::msg::msg;
use crate::{AppWindow, Msg, TableRow, WatchUi};

use super::tail::{self, Step, TailModel};
use super::*;

impl Watch {
    pub(super) fn push_if_shown(&self, ui: &AppWindow, key: &Scope) {
        if lock(&self.st).shown.as_ref() == Some(key) {
            self.push(ui);
        }
    }

    /// Pushes the shown tab. UI thread only.
    pub fn push(&self, ui: &AppWindow) {
        self.note_live();
        let g = ui.global::<WatchUi>();
        let mut guard = lock(&self.st);
        let st = &mut *guard;
        st.dirty = false;
        let Some(s) = st.shown.clone() else { return };
        let Some(t) = st.tabs.get(&s) else { return };
        g.set_scope(s.label().into());
        g.set_db(s.db.as_str().into());
        g.set_coll(s.coll.as_str().into());
        g.set_mode(t.mode.into());
        g.set_changes_live(t.changes.status == "recording");
        g.set_queries_live(t.queries.status == "recording");

        // ---- changes ----
        let c = &t.changes;
        g.set_status(c.status.into());
        g.set_error(c.error.clone().unwrap_or_default());
        g.set_denied(c.denied);
        let mut counts = [0i32; 5];
        for e in &c.events {
            counts[op_index(e.op)] += 1;
        }
        g.set_op_counts(ModelRc::new(VecModel::from(counts.to_vec())));
        g.set_op_on(ModelRc::new(VecModel::from(CHANGE_OPS.iter().map(|o| c.ops.contains(o)).collect::<Vec<_>>())));
        g.set_total(c.events.len() as i32);
        g.set_dropped(c.dropped.min(i32::MAX as u64) as i32);
        if g.get_search() != c.text.as_str() {
            g.set_search(c.text.as_str().into());
        }
        let view = changes_view(&s, c);
        let filter = c.filter();
        let all = filter.ops.len() == CHANGE_OPS.len() && filter.text.trim().is_empty();
        let shows = |e: &&ChangeEvent| all || matches_filter(e, &filter);
        let first = c.events.first().map(|e| e.seq);
        match tail::step(&st.visible, st.last_seq, first, st.rows_view.as_ref() == Some(&view)) {
            Step::Rebuild => {
                let visible: Vec<&ChangeEvent> = c.events.iter().filter(shows).collect();
                st.visible = visible.iter().map(|e| e.seq).collect();
                CHANGE_ROWS.with(|m| {
                    m.reset(visible.into_iter().map(event_row).collect());
                    g.set_rows(ModelRc::from(m.clone()));
                });
                st.rows_view = Some(view);
            }
            Step::Tail { drop, after } => {
                let from = c.events.partition_point(|e| e.seq <= after);
                let added: Vec<&ChangeEvent> = c.events[from..].iter().filter(shows).collect();
                st.visible.drain(..drop);
                st.visible.extend(added.iter().map(|e| e.seq));
                CHANGE_ROWS.with(|m| {
                    m.drop_front(drop);
                    m.append(added.into_iter().map(event_row).collect());
                });
            }
        }
        st.last_seq = c.seq;
        let sel_row = c.selected.and_then(|s| st.visible.binary_search(&s).ok()).map_or(-1, |i| i as i32);
        g.set_selected(sel_row);
        g.set_d_tab(c.d_tab.into());
        let selected = c.selected.and_then(|s| c.events.iter().find(|e| e.seq == s));
        let key = (s.clone(), c.selected, c.pre_images);
        if st.detail.as_ref() != Some(&key) {
            push_event_detail(&g, c, selected);
            st.detail = Some(key);
            st.history = None;
        }
        // The selected document's history grows with new events of it.
        let range = (first, c.seq);
        if st.history != Some(range) {
            push_history(&g, c, selected);
            st.history = Some(range);
        }

        // ---- queries ----
        let q = &t.queries;
        g.set_q_status(q.status.into());
        g.set_q_unavailable(q.unavailable.0.into());
        g.set_q_unavailable_detail(q.unavailable.1.as_str().into());
        g.set_q_error(q.error.clone().unwrap_or_default());
        let mut kc = [0i32; 3];
        for e in &q.entries {
            kc[kind_index(e.kind)] += 1;
        }
        g.set_q_kind_counts(ModelRc::new(VecModel::from(kc.to_vec())));
        g.set_q_needs_index_count(q.entries.iter().filter(|e| index_hint(e).is_some()).count().min(i32::MAX as usize) as i32);
        g.set_q_kind_on(ModelRc::new(VecModel::from(QUERY_KINDS.iter().map(|k| q.kinds.contains(k)).collect::<Vec<_>>())));
        g.set_q_needs_index(q.needs_index);
        g.set_q_total(q.entries.len() as i32);
        g.set_q_dropped(q.dropped.min(i32::MAX as u64) as i32);
        if g.get_q_search() != q.text.as_str() {
            g.set_q_search(q.text.as_str().into());
        }
        if q.status != "idle" {
            g.set_q_capture_all(q.capture_all);
            g.set_q_slowms(q.slowms.to_string().into());
        }
        let q_view = queries_view(&s, q);
        let q_filter = QueryFilter { kinds: q.kinds.clone(), needs_index: q.needs_index, text: q.text.clone() };
        let q_all = q.kinds.len() == QUERY_KINDS.len() && !q.needs_index && q.text.trim().is_empty();
        let q_shows = |e: &&QueryEntry| q_all || matches_query_filter(e, &q_filter);
        let q_first = q.entries.first().map(|e| e.seq);
        match tail::step(&st.q_visible, st.q_last_seq, q_first, st.q_rows_view.as_ref() == Some(&q_view)) {
            Step::Rebuild => {
                let visible: Vec<&QueryEntry> = q.entries.iter().filter(q_shows).collect();
                st.q_visible = visible.iter().map(|e| e.seq).collect();
                QUERY_ROWS.with(|m| {
                    m.reset(visible.into_iter().map(query_row).collect());
                    g.set_q_rows(ModelRc::from(m.clone()));
                });
                st.q_rows_view = Some(q_view);
            }
            Step::Tail { drop, after } => {
                let from = q.entries.partition_point(|e| e.seq <= after);
                let added: Vec<&QueryEntry> = q.entries[from..].iter().filter(q_shows).collect();
                st.q_visible.drain(..drop);
                st.q_visible.extend(added.iter().map(|e| e.seq));
                QUERY_ROWS.with(|m| {
                    m.drop_front(drop);
                    m.append(added.into_iter().map(query_row).collect());
                });
            }
        }
        st.q_last_seq = q.seq;
        let q_sel_row = q.selected.and_then(|s| st.q_visible.binary_search(&s).ok()).map_or(-1, |i| i as i32);
        g.set_q_selected(q_sel_row);
        g.set_q_tab(q.q_tab.into());
        let q_key = (s.clone(), q.selected);
        if st.q_detail.as_ref() == Some(&q_key) {
            return;
        }
        st.q_detail = Some(q_key);
        match q.selected.and_then(|s| q.entries.iter().find(|e| e.seq == s)) {
            Some(e) => {
                let metrics = [
                    if e.plan.is_empty() { "—".to_string() } else { e.plan.clone() },
                    format_count(e.docs_examined),
                    format_count(e.keys_examined),
                    format_count(e.returned),
                    format_count(e.affected),
                ];
                let metrics: Vec<SharedString> = metrics.into_iter().map(SharedString::from).collect();
                g.set_q_metrics(ModelRc::new(VecModel::from(metrics)));
                g.set_q_hint(match index_hint(e) {
                    Some(IndexHint::Collscan) => msg("watch_q_hint_collscan", &[&format_count(e.docs_examined)]),
                    Some(IndexHint::Ratio { examined, returned }) => msg("watch_q_hint_ratio", &[&format_count(Some(examined)), &format_count(Some(returned))]),
                    None => Msg::default(),
                });
                g.set_q_command(query_statement(e).unwrap_or_else(|| pretty(&e.command)).into());
                g.set_q_json(pretty(&e.raw).into());
            }
            None => {
                g.set_q_metrics(ModelRc::default());
                g.set_q_hint(Msg::default());
                g.set_q_command("".into());
                g.set_q_json("".into());
            }
        }
    }
}

thread_local! {
    /// The event / query tables on screen, updated in place (see [`tail`]).
    static CHANGE_ROWS: Rc<TailModel<TableRow>> = Rc::new(TailModel::default());
    static QUERY_ROWS: Rc<TailModel<TableRow>> = Rc::new(TailModel::default());
}

/// What the event table was built from: the tab and its filter (operations as a bit set, text).
pub(super) type ChangesView = (Scope, u8, String);
/// The query table's: the tab, kinds (bit set), "needs an index", text.
pub(super) type QueriesView = (Scope, u8, bool, String);

fn changes_view(s: &Scope, c: &Changes) -> ChangesView {
    let ops = CHANGE_OPS.iter().enumerate().filter(|(_, o)| c.ops.contains(o)).fold(0u8, |m, (i, _)| m | 1 << i);
    (s.clone(), ops, c.text.clone())
}

fn queries_view(s: &Scope, q: &Queries) -> QueriesView {
    let kinds = QUERY_KINDS.iter().enumerate().filter(|(_, k)| q.kinds.contains(k)).fold(0u8, |m, (i, _)| m | 1 << i);
    (s.clone(), kinds, q.needs_index, q.text.clone())
}

fn event_row(e: &ChangeEvent) -> TableRow {
    let id = e.id.as_ref().map(format_key).unwrap_or_default();
    row(vec![clock(e.time), e.op_type.clone(), e.ns.clone(), id, event_summary(e)], false, false, false)
}

fn query_row(e: &QueryEntry) -> TableRow {
    let docs = format!("{} → {}", format_count(e.docs_examined), format_count(e.returned.or(e.affected)));
    let coll = if e.coll.is_empty() { e.ns.clone() } else { e.coll.clone() };
    row(vec![clock(e.time), format_millis(e.millis), e.name.clone(), coll, e.plan.clone(), docs], e.collscan, false, false)
}

/// Other events of the selected event's document (0.6.0 details "History").
fn push_history(g: &WatchUi<'_>, c: &Changes, e: Option<&ChangeEvent>) {
    let history: Vec<TableRow> = match e.and_then(|e| e.id_text.as_deref().map(|id| (e, id))) {
        Some((e, id)) => c
            .events
            .iter()
            .filter(|x| x.ns == e.ns && x.id_text.as_deref() == Some(id))
            .map(|x| row(vec![clock(x.time), x.op_type.clone(), event_summary(x)], x.seq == e.seq, false, false))
            .collect(),
        None => vec![],
    };
    g.set_d_history(ModelRc::new(VecModel::from(history)));
}

/// The detail pane of the selected change event.
fn push_event_detail(g: &WatchUi<'_>, c: &Changes, e: Option<&ChangeEvent>) {
    let Some(e) = e else {
        g.set_d_head("".into());
        g.set_d_id("".into());
        g.set_d_after("".into());
        g.set_d_changes(ModelRc::default());
        g.set_d_doc("".into());
        g.set_d_json("".into());
        g.set_d_caption(Msg::default());
        return;
    };
    g.set_d_head(format!("{} · {} · {}", e.op_type, e.ns, clock(e.time)).into());
    g.set_d_id(e.id_text.clone().unwrap_or_default().into());
    g.set_d_can_open(e.op != ChangeOp::Delete);
    // Update / replace: the document after the change, under the field table (0.6.0 details).
    let after = matches!(e.op, ChangeOp::Update | ChangeOp::Replace).then(|| e.after.as_deref().map(pretty)).flatten();
    g.set_d_after(after.unwrap_or_default().into());
    let (caption, warn, doc, changes) = event_detail(e, c.pre_images);
    g.set_d_caption(caption);
    g.set_d_caption_warn(warn);
    g.set_d_doc(doc.into());
    let rows: Vec<TableRow> = changes.into_iter().map(|cells| row(cells, false, false, false)).collect();
    g.set_d_changes(ModelRc::new(VecModel::from(rows)));
    g.set_d_json(pretty(&e.raw).into());
}

/// `(caption, caption is a warning, whole-document text, change rows [field, before, after])` of an event.
pub fn event_detail(e: &ChangeEvent, pre_images: bool) -> (Msg, bool, String, Vec<Vec<String>>) {
    match e.op {
        ChangeOp::Insert => (msg("watch_inserted_doc", &[]), false, e.after.as_deref().map(pretty).unwrap_or_default(), vec![]),
        ChangeOp::Delete => match &e.before {
            Some(b) => (msg("watch_deleted_doc", &[]), false, pretty(b), vec![]),
            None => (msg("watch_deleted_unknown", &[]), true, String::new(), vec![]),
        },
        ChangeOp::Other => (msg("watch_other_event", &[&e.op_type]), false, String::new(), vec![]),
        ChangeOp::Update | ChangeOp::Replace => {
            let changes: Vec<Vec<String>> = event_changes(e)
                .into_iter()
                .map(|c| {
                    let after = if c.kind == ChangeKind::Removed { "—".to_string() } else { value_text(c.after.as_ref()) };
                    vec![c.path, value_text(c.before.as_ref()), after]
                })
                .collect();
            let (caption, warn) = match e.before_source {
                BeforeSource::PreImage => (msg("watch_before_from_preimage", &[]), false),
                BeforeSource::None if e.op == ChangeOp::Update => {
                    (msg(if pre_images { "watch_before_unknown" } else { "watch_before_unknown_preimages" }, &[]), true)
                }
                _ if changes.is_empty() => (msg("watch_no_field_changes", &[]), false),
                _ => (Msg::default(), false),
            };
            (caption, warn, String::new(), changes)
        }
    }
}
