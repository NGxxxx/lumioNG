//! Explain of a query tab: the plan request, index suggestion / creation, "move $match first".

use std::sync::Arc;

use lumio_core::services::{index, query};
use lumio_core::state::AppState;
use lumio_domain::explain_plan::{summarize_explain, ExplainVerdict};
use lumio_domain::index_advisor::suggest_index;

use crate::bridge::lock;
use crate::msg::msg;

use super::*;

impl QueryTabs {
    /// Explain: runs the script first when there is no plan source from the last run (or the
    /// editor changed since), then shows the plan.
    pub(super) fn explain(self: &Arc<Self>) {
        let Some(id) = self.active_id() else { return };
        self.with_tab(id, Tab::show_result);
        // Gated first, even with a plan at hand (0.6.0 `explainAfterRun`).
        let intended = self.intended_session(id);
        if self.gate_switch(id, intended.clone(), String::new(), true) {
            return;
        }
        let ready = self.with_tab(id, |t| t.explain.hint.is_some() && !t.explain.dirty && !t.running).unwrap_or(false);
        if ready {
            self.with_tab(id, |t| t.view = View::Explain);
            self.start_explain();
        } else {
            self.with_tab(id, |t| t.explain.after_run = true);
            self.run(RunKind::All, intended);
            // A run that never started (no db, confirm or session switch pending…) must not explain later.
            let waiting = {
                let st = lock(&self.st);
                st.pending.is_some() || st.pending_switch.is_some()
            };
            if !self.with_tab(id, |t| t.running).unwrap_or(false) && !waiting {
                self.with_tab(id, |t| t.explain.after_run = false);
            }
        }
    }

    pub(super) fn start_explain(self: &Arc<Self>) {
        let Some(id) = self.active_id() else { return };
        let Some((session, hint, gen)) = self.with_tab(id, |t| {
            t.explain.gen += 1;
            (t.session.clone(), t.explain.hint.clone(), t.explain.gen)
        }) else {
            return;
        };
        let Some(h) = hint else { return };
        self.with_tab(id, |t| {
            t.explain.loading = true;
            t.explain.error = None;
        });
        self.refresh();
        let (core, timeout) = (self.b.core.clone(), self.timeout_ms());
        let me = self.clone();
        self.b.run(
            async move {
                let state = core.state::<AppState>();
                let r = if h.cursor_kind == "agg" {
                    query::explain_aggregate(session, h.db, h.coll, h.query, Some(h.skip), h.limit, Some(timeout), state).await
                } else {
                    query::explain_find(session, h.db, h.coll, Some(h.query), h.sort, h.projection, h.skip, h.limit, Some(timeout), state).await
                };
                r.map_err(|e| Text::of_error(&e))
            },
            move |_, res| me.apply_explain(id, gen, res),
        );
    }

    /// An explain reply (tests call it directly).
    pub fn apply_explain(self: &Arc<Self>, id: u64, gen: u64, res: Result<String, Text>) {
        self.with_tab(id, |t| {
            if t.explain.gen != gen {
                return;
            }
            t.explain.loading = false;
            match res {
                Ok(json) => {
                    let v: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
                    t.explain.summary = Some(summarize_explain(&v));
                    t.explain.raw = outcome::pretty(&json);
                }
                Err(e) => t.explain.error = Some(e),
            }
        });
        self.refresh();
    }

    pub(super) fn suggestion(t: &Tab) -> Option<lumio_domain::index_advisor::IndexSuggestion> {
        let s = t.explain.summary.as_ref()?;
        if !matches!(s.verdict, ExplainVerdict::Collscan | ExplainVerdict::IxscanInefficient) {
            return None;
        }
        let h = t.explain.hint.as_ref()?;
        suggest_index(&h.coll, &h.query, h.sort.as_deref())
    }

    pub(super) fn copy_suggestion(self: &Arc<Self>) {
        let Some(id) = self.active_id() else { return };
        if let Some(s) = self.with_tab(id, |t| Self::suggestion(t)).flatten() {
            self.b.with_ui(|ui| {
                ui.invoke_copy_text(s.snippet.into());
                ui.set_status(msg("about_dialog_copied", &[]));
            });
        }
    }

    pub(super) fn ask_create_index(self: &Arc<Self>) {
        let Some(id) = self.active_id() else { return };
        let Some((s, coll, session)) = self.with_tab(id, |t| Self::suggestion(t).map(|s| (s, t.explain.hint.as_ref().map(|h| h.coll.clone()).unwrap_or_default(), t.session.clone()))).flatten() else {
            return;
        };
        let prod = self.sessions.session_env(&session).as_deref() == Some("prod");
        self.set_dialog2("create-index", &s.snippet, &coll, prod);
    }

    pub(super) fn create_index(self: &Arc<Self>) {
        let Some(id) = self.active_id() else { return };
        let Some((s, hint, session)) = self.with_tab(id, |t| Self::suggestion(t).zip(t.explain.hint.clone()).map(|(s, h)| (s, h, t.session.clone()))).flatten() else {
            return;
        };
        let core = self.b.core.clone();
        let keys = serde_json::Value::Object(s.keys.clone()).to_string();
        let me = self.clone();
        self.b.run(
            async move { index::create_index(session, hint.db, hint.coll, keys, false, None, false, None, None, None, core.state::<AppState>()).await.map_err(|e| Text::of_error(&e)) },
            move |_, res| {
                match res {
                    Ok(()) => {
                        me.with_tab(id, |t| t.explain.prev = t.explain.summary.clone());
                        me.start_explain();
                    }
                    Err(e) => {
                        me.with_tab(id, |t| t.explain.error = Some(e));
                        me.refresh();
                    }
                }
            },
        );
    }

    pub(super) fn move_match_first(self: &Arc<Self>) {
        let Some(id) = self.active_id() else { return };
        self.builder_sync_from_script(id);
        if self.builder_move_match_first(id) {
            self.with_tab(id, |t| {
                t.explain.dirty = true;
                t.explain.after_run = false;
            });
            self.explain();
        }
    }
}
