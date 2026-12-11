//! Running a query tab's script: confirm gates, the run on the runtime, applying the outcome,
//! history, cancel and result paging.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use lumio_core::bson_json::RawDoc;
use lumio_core::query_library::QueryNode;
use lumio_core::script::outcome::ConsoleEntry;
use lumio_core::services::{query, script};
use lumio_core::state::{with_run_cancel, AppState};
use lumio_core::{Core, Sink};
use lumio_domain::confirm_policy::{can_suppress, DestructiveOp};
use lumio_domain::environment::Environment;
use lumio_domain::paging::{clamp_page, page_count, skip_for};
use lumio_domain::query_history::RunRecord;
use lumio_domain::query_statement::statement_at;
use lumio_domain::script_outcome::DisplayMode;
use lumio_domain::script_scan::{scan_critical, scan_destructive, with_loaded_snippets, DEFAULT_LOAD_DEPTH};

use crate::AppWindow;
use crate::bridge::lock;
use super::outcome::{Recipe, Shown};

use super::*;

impl QueryTabs {
    /// [`Self::run`] for the shown tab, meant for the session the strip shows.
    pub(super) fn run_shown(self: &Arc<Self>, kind: RunKind) {
        let intended = self.active_id().and_then(|id| self.intended_session(id));
        self.run(kind, intended);
    }

    /// Run (whole script), Run selection (falls back to the whole script) or Run statement at cursor.
    /// `intended` is the session the caller means (the focused one): another one than the tab's own
    /// asks "Switch session before running?" first.
    pub fn run(self: &Arc<Self>, kind: RunKind, intended: Option<String>) {
        let Some(id) = self.active_id() else { return };
        self.with_tab(id, Tab::show_result);
        let text = editor::text(id);
        let script = match kind {
            RunKind::All => text,
            RunKind::Selection => match editor::selection(id) {
                Some((a, b)) if text.chars().skip(a).take(b - a).any(|c| !c.is_whitespace()) => text.chars().skip(a).take(b - a).collect(),
                _ => text,
            },
            RunKind::Statement => match statement_at(&text, editor::caret(id)) {
                Some((a, b)) => text.chars().skip(a).take(b - a).collect(),
                None => text,
            },
        };
        self.request_run(id, script, intended);
    }

    /// The session switch gate (0.6.0 `guardSessionSwitch`), then the confirm gates of
    /// `scriptRun.run`, then the run.
    pub fn request_run(self: &Arc<Self>, id: u64, script: String, intended: Option<String>) {
        let Some(session) = self.with_tab(id, |t| t.session.clone()) else { return };
        if self.gate_switch(id, intended, script.clone(), false) {
            return;
        }
        let db = self.current_db(id);
        if !db.is_empty() {
            self.with_tab(id, |t| t.db = db.clone());
        }
        if db.is_empty() {
            self.with_tab(id, |t| t.error = Some(Text::key("query_tab_select_db_first")));
            return self.refresh();
        }
        // Snippets pulled in by load("name") run with the same rights: scan them too. A load() that
        // cannot be traced to a known snippet (or an unreadable library) counts as destructive.
        let (scanned, unresolved) = {
            let lib = lock(&self.lib);
            let ready = lib.loaded && lib.load_error.is_none();
            let lookup = |name: &str| -> Option<String> {
                if !ready {
                    return None;
                }
                lib.nodes.iter().find_map(|n| match n {
                    QueryNode::Query { name: n, statement, .. } if n.as_str() == name => Some(statement.clone()),
                    _ => None,
                })
            };
            with_loaded_snippets(&script, &lookup, DEFAULT_LOAD_DEPTH)
        };
        let critical = scan_critical(&scanned);
        let pending = Pending { tab: id, session: session.clone(), db: db.clone(), script: script.clone() };
        if !critical.is_empty() {
            lock(&self.st).pending = Some(pending);
            return self.set_dialog("critical", &critical[0], false);
        }
        let mut ops = scan_destructive(&scanned);
        if unresolved {
            ops.push("load".into());
        }
        let env = self.sessions.session_env(&session).and_then(|e| Environment::parse(&e)).unwrap_or_default();
        let prod = !can_suppress(env, DestructiveOp::Script);
        let suppressed = self.prefs.get(SUPPRESS_KEY).as_deref() == Some("true");
        if !ops.is_empty() && (prod || !suppressed) {
            lock(&self.st).pending = Some(pending);
            return self.set_dialog("destructive", &ops.join(", "), prod);
        }
        self.execute(id, &db, &script, false);
    }

    /// "Run against <to>": rebinds the tab and runs again (0.6.0 `confirmSessionSwitch`).
    pub(super) fn confirm_switch(self: &Arc<Self>) {
        let p = {
            let mut st = lock(&self.st);
            st.dialog.clear();
            st.pending_switch.take()
        };
        let Some(p) = p else { return self.refresh() };
        // Explain works on the tab on screen: refused if the asking tab is no longer shown.
        if p.explain && self.active_id() != Some(p.tab) {
            self.with_tab(p.tab, |t| t.explain.after_run = false);
            return self.refresh();
        }
        self.rebind_session(p.tab, &p.to);
        if p.explain {
            self.explain();
        } else {
            self.request_run(p.tab, p.script, Some(p.to));
        }
    }

    /// Drops the pending switch: nothing runs, nothing is rebound; an Explain waiting for the run is off.
    pub(super) fn cancel_switch(self: &Arc<Self>) {
        let p = {
            let mut st = lock(&self.st);
            st.dialog.clear();
            st.pending_switch.take()
        };
        if let Some(p) = p {
            self.with_tab(p.tab, |t| t.explain.after_run = false);
        }
        self.refresh();
    }

    /// Starts the script on the runtime; printed lines stream into the console.
    pub(super) fn execute(self: &Arc<Self>, id: u64, db: &str, script: &str, confirmed: bool) {
        let Some(session) = self.with_tab(id, |t| t.session.clone()) else { return };
        if !self.sessions.session_info(&session).is_some_and(|s| s.live) {
            self.with_tab(id, |t| t.error = Some(Text::key("app_query_session_closed")));
            return self.refresh();
        }
        let Some(gen) = self.begin_run(id) else { return };
        let Some(token) = self.with_tab(id, |t| t.cancel.clone()) else { return };
        let (core, timeout) = (self.b.core.clone(), self.timeout_ms());
        let cap = if self.cap_unlimited() { 0 } else { self.cap() };
        // Printed lines: buffered on the script thread, appended on the UI thread at most once per
        // event-loop turn (up to 1,000 lines/s must not mean 1,000 model rebuilds).
        let buf: Arc<Mutex<Vec<ConsoleEntry>>> = Arc::default();
        let scheduled = Arc::new(AtomicBool::new(false));
        let sink = {
            let (buf, scheduled, ui, me) = (buf.clone(), scheduled.clone(), self.b.ui.clone(), self.clone());
            Sink::new(move |e: ConsoleEntry| {
                lock(&buf).push(e);
                if !scheduled.swap(true, Ordering::AcqRel) {
                    let (buf, scheduled, me) = (buf.clone(), scheduled.clone(), me.clone());
                    let _ = ui.upgrade_in_event_loop(move |_| {
                        scheduled.store(false, Ordering::Release);
                        let lines = std::mem::take(&mut *lock(&buf));
                        let shown = me.with_tab(id, |t| {
                            if t.gen == gen && t.running {
                                t.console.extend(lines);
                            }
                        });
                        if shown.is_some() && me.active_id() == Some(id) {
                            me.refresh();
                        }
                    });
                }
            })
        };
        let (db, script) = (db.to_string(), script.to_string());
        let me = self.clone();
        let work = with_run_cancel(token, run_job(core, session.clone(), db.clone(), script.clone(), timeout, cap, confirmed, sink));
        self.b.run(work, move |ui, done| {
            // 0.6.0 logged a run once the script came back (not when it failed to run at all).
            if done.outcome.is_ok() {
                me.log_run(&session, &script, done.elapsed_ms);
            }
            me.apply_run(ui, id, gen, &db, &script, done)
        });
    }

    /// Resets the tab for a fresh run; returns its generation.
    pub(super) fn begin_run(self: &Arc<Self>, id: u64) -> Option<u64> {
        let gen = self.with_tab(id, |t| {
            t.gen += 1;
            t.running = true;
            t.page_loading = None;
            t.preview_loading = false;
            t.cancel = Arc::default();
            t.error = None;
            t.console.clear();
            t.expanded.clear();
            t.result = ResultSnapshot::default();
            t.ack = None;
            t.preview_stash = None;
            t.preview = None;
            let after = t.explain.after_run;
            t.explain = ExplainState { after_run: after, ..Default::default() };
            t.gen
        })?;
        grid::set_rows::<&str>(id, &[], 0);
        self.refresh();
        Some(gen)
    }

    /// A finished run (tests call it with a hand-made `RunDone`).
    pub fn apply_run(self: &Arc<Self>, _ui: &AppWindow, id: u64, gen: u64, db: &str, script: &str, done: RunDone) {
        let mut rows_for_grid: Option<(Vec<String>, usize)> = None;
        let mut explain_now = false;
        let applied = self.with_tab(id, |t| {
            if t.gen != gen {
                return false;
            }
            t.running = false;
            t.elapsed_ms = Some(done.elapsed_ms);
            t.result = ResultSnapshot::default();
            t.ack = None;
            t.preview_stash = None;
            t.preview = None;
            rows_for_grid = Some((Vec::new(), 0));
            match done.outcome {
                Err(e) => t.error = Some(e),
                Ok(o) => {
                    let r = outcome::render(&o);
                    t.console = o.console.clone();
                    t.explain.hint = o.explain_hint.clone();
                    t.explain.dirty = false;
                    t.result.mode = Some(r.mode);
                    t.result.capped = r.capped;
                    t.result.cap_bytes = r.capped && cap_was_bytes(&r.shown, done.cap);
                    if let Shown::Rows(rows) = &r.shown {
                        t.result.cap_rows = rows.len();
                    }
                    t.result.provenance = o.provenance.as_ref().map(|p| (p.db.clone(), p.coll.clone()));
                    t.result.reshaped = o.reshaped;
                    match r.shown {
                        Shown::Rows(rows) => {
                            t.result.total = rows.len();
                            rows_for_grid = Some((rows, 0));
                        }
                        Shown::Paged(recipe) => {
                            t.result.page = 1;
                            match done.page {
                                Some(Ok(page)) => {
                                    let rows: Vec<String> = page.iter().map(|d| d.get().to_string()).collect();
                                    t.result.total = rows.len();
                                    rows_for_grid = Some((rows, recipe.base_skip.max(0) as usize));
                                }
                                Some(Err(e)) => t.error = Some(e),
                                None => {}
                            }
                            match done.total {
                                Some(Ok(n)) => t.result.total = n as usize,
                                Some(Err(e)) => t.error = Some(e),
                                None => {}
                            }
                            t.result.recipe = Some(recipe);
                        }
                        Shown::Text(text) => {
                            if r.mode == DisplayMode::Ack {
                                if let lumio_core::script::outcome::ResultDisplay::Ack { json } = &o.result {
                                    t.ack = Some(json.clone());
                                }
                            }
                            t.result.value_text = text;
                        }
                        Shown::Nothing => {}
                    }
                    if let Some(e) = r.error {
                        t.error = Some(Text::raw(e));
                    }
                    t.view = t.view.after_run(r.mode, !t.console.is_empty());
                }
            }
            if t.explain.after_run {
                t.explain.after_run = false;
                if t.explain.hint.is_some() {
                    t.view = View::Explain;
                    explain_now = true;
                } else if t.error.is_none() {
                    t.view = View::Explain;
                    t.explain.error = Some(Text::key("app_query_explain_unavailable"));
                }
            }
            true
        });
        if applied != Some(true) {
            return;
        }
        if let Some((rows, offset)) = rows_for_grid {
            grid::set_rows(id, &rows, offset);
            self.peek_sync(id);
        }
        self.record_history(id, db, script, done.elapsed_ms);
        if explain_now {
            self.start_explain();
        }
        self.refresh();
    }

    pub(super) fn record_history(&self, id: u64, db: &str, script: &str, ms: u64) {
        let Some((session, err, ack, total)) = self.with_tab(id, |t| {
            (t.session.clone(), t.error.as_ref().map(|e| if e.key.is_empty() { e.arg.clone() } else { e.key.clone() }), t.ack.clone(), t.result.total)
        }) else {
            return;
        };
        let info = self.sessions.session_info(&session);
        self.history.record(
            &self.prefs,
            RunRecord {
                tab_id: Some(id as i64),
                session_label: info.as_ref().map(|i| i.label.clone()).unwrap_or_default(),
                conn_id: info.and_then(|i| i.conn_id).map(i64::from),
                db: db.into(),
                script: script.into(),
                at: now_ms(),
                ms: Some(ms as f64),
                outcome: outcome::history_outcome(err.as_deref(), ack.as_deref(), total),
            },
        );
    }

    /// Stop: cancels the shown tab's run only (its own token), not other tabs or collection loads.
    pub(super) fn cancel(self: &Arc<Self>) {
        let Some(id) = self.active_id() else { return };
        self.with_tab(id, |t| t.cancel.store(true, Ordering::Relaxed));
    }

    // ---- paging ----------------------------------------------------------------------------

    pub(super) fn page_to(self: &Arc<Self>, page: usize) {
        let Some(id) = self.active_id() else { return };
        let Some((session, recipe, pages, gen, token)) = self.with_tab(id, |t| {
            let pages = page_count(t.result.total, PAGE_SIZE);
            if !t.running {
                t.cancel = Arc::default();
            }
            (t.session.clone(), t.result.recipe.clone(), pages, t.gen, t.cancel.clone())
        }) else {
            return;
        };
        let Some(recipe) = recipe.filter(|r| r.fixed_limit.is_none()) else { return };
        let page = clamp_page(page as f64, pages);
        let seq = PAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        self.with_tab(id, |t| t.page_loading = Some(seq));
        self.refresh();
        let (core, timeout) = (self.b.core.clone(), self.timeout_ms());
        let me = self.clone();
        self.b.run(with_run_cancel(token, fetch_page(core, session, recipe.clone(), page, timeout)), move |_, res| {
            let mut rows_for_grid = None;
            me.with_tab(id, |t| {
                if t.page_loading == Some(seq) {
                    t.page_loading = None;
                }
                if t.gen != gen {
                    return;
                }
                match res {
                    Ok(docs) => {
                        let rows: Vec<String> = docs.iter().map(|d| d.get().to_string()).collect();
                        rows_for_grid = Some((rows, recipe.base_skip.max(0) as usize + skip_for(page, PAGE_SIZE)));
                        t.result.page = page;
                    }
                    Err(e) => t.error = Some(e),
                }
            });
            if let Some((rows, offset)) = rows_for_grid {
                grid::set_rows(id, &rows, offset);
                me.peek_sync(id);
            }
            me.refresh();
        });
    }
}

/// Numbers the page fetches, so only the newest one clears the tab's loading bar.
static PAGE_SEQ: AtomicU64 = AtomicU64::new(1);

/// The runtime half of a run: the script, then (for a pure cursor) its first page and count.
#[allow(clippy::too_many_arguments)]
async fn run_job(core: Core, session: String, db: String, script_text: String, timeout: u64, cap: u64, confirmed: bool, sink: Sink<ConsoleEntry>) -> RunDone {
    let started = Instant::now();
    let outcome = script::run_script(session.clone(), db, script_text, Some(timeout), Some(cap), confirmed, sink, core.clone(), core.state::<AppState>())
        .await
        .map_err(|e| Text::of_error(&e));
    let (mut page, mut total) = (None, None);
    if let Ok(o) = &outcome {
        if let Shown::Paged(r) = outcome::render(o).shown {
            if r.fixed_limit.is_none() {
                total = Some(count(core.clone(), session.clone(), r.clone(), timeout).await);
            }
            page = Some(fetch_page(core, session, r, 1, timeout).await);
        }
    }
    RunDone { outcome, page, total, elapsed_ms: started.elapsed().as_millis() as u64, cap }
}

/// One page of a paged result (`fetchPagedPage`): a fixed `.limit(n)` is fetched whole.
async fn fetch_page(core: Core, session: String, r: Recipe, page: usize, timeout: u64) -> Result<Vec<RawDoc>, Text> {
    let (skip, limit) = match r.fixed_limit {
        Some(l) => (r.base_skip, l),
        None => (r.base_skip + skip_for(page, PAGE_SIZE) as i64, PAGE_SIZE as i64),
    };
    let res = if r.kind == "agg" {
        query::aggregate(session, r.db, r.coll, r.query, Some(skip), Some(limit), Some(timeout), core.clone(), core.state::<AppState>()).await
    } else {
        query::query_page(session, r.db, r.coll, skip, limit, Some(r.query), r.sort, r.projection, Some(timeout), core.clone(), core.state::<AppState>()).await
    };
    res.map_err(|e| Text::of_error(&e))
}

/// Total of a paged result (the whole match, ignoring the script's own skip / limit).
async fn count(core: Core, session: String, r: Recipe, timeout: u64) -> Result<u64, Text> {
    let res = if r.kind == "agg" {
        query::aggregate_count(session, r.db, r.coll, r.query, Some(timeout), core.state::<AppState>()).await
    } else {
        query::count_documents(session, r.db, r.coll, Some(r.query), Some(timeout), core.state::<AppState>()).await
    };
    res.map_err(|e| Text::of_error(&e))
}

/// A capped result stopped at the 48 MB byte cap rather than at the row cap (`cap` 0 = unlimited):
/// fewer rows than the cap came back.
fn cap_was_bytes(shown: &Shown, cap: u64) -> bool {
    match shown {
        Shown::Rows(rows) => cap == 0 || (rows.len() as u64) < cap,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_byte_cap_is_told_apart_from_the_row_cap() {
        let rows = |n: usize| Shown::Rows(vec!["{}".to_string(); n]);
        assert!(!cap_was_bytes(&rows(1000), 1000), "stopped at the row cap");
        assert!(cap_was_bytes(&rows(812), 1000), "fewer rows than the cap: the 48 MB cap");
        assert!(cap_was_bytes(&rows(5000), 0), "unlimited rows: only the byte cap applies");
        assert!(!cap_was_bytes(&Shown::Nothing, 1000));
    }
}
