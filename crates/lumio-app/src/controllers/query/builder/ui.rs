//! The builder half of `QueryTabs`: wiring, card counts / indexes / field samples on the runtime,
//! the stage preview, and pushing the cards to the window.

use std::sync::Arc;
use std::time::Duration;

use lumio_core::services::{index, query};
use lumio_core::state::AppState;
use lumio_domain::doc::Doc;
use lumio_domain::field_info::FieldInfo;
use lumio_domain::filter_chips::{Chip, ChipOp};
use lumio_domain::pipeline_stages::pipeline_to_json;
use lumio_domain::script_outcome::DisplayMode;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::bridge::lock;
use crate::controllers::query::builder_forms as forms;
use crate::controllers::query::{editor, grid, now_ms, QueryTabs, ResultSnapshot, Tab, Text};

use super::*;

impl QueryTabs {
    pub(in crate::controllers::query) fn wire_builder(self: &Arc<Self>, ui: &AppWindow) {
        crate::controllers::suggest::init(ui);
        let g = ui.global::<QueryUi>();
        let options: Vec<crate::StageOption> =
            stage_options().into_iter().map(|(cat, name, detail)| crate::StageOption { cat: cat.into(), name: name.into(), detail: detail.into() }).collect();
        g.set_stage_options(ModelRc::new(VecModel::from(options)));
        let ops: Vec<slint::SharedString> = FORM_OPS.iter().map(|o| o.as_str().into()).collect();
        g.set_chip_ops(ModelRc::new(VecModel::from(ops)));
        let me = self.clone();
        g.on_stage_add(move |name| me.builder_edit(|b| {
            b.add(&name);
            true
        }));
        let me = self.clone();
        g.on_stage_template(move |i| {
            me.builder_edit(|b| {
                b.template(i.max(0) as usize);
                false
            });
            me.builder_load_fields_at_end();
        });
        let me = self.clone();
        g.on_tpl_edit(move |q, v| me.builder_edit(|b| {
            b.tpl_edit(q.max(0) as usize, &v);
            false
        }));
        let me = self.clone();
        g.on_tpl_apply(move || me.builder_edit(|b| b.tpl_apply()));
        let me = self.clone();
        g.on_tpl_cancel(move || me.builder_edit(|b| {
            b.tpl = None;
            false
        }));
        let me = self.clone();
        g.on_stage_action(move |i, a| me.builder_edit(|b| b.action(i.max(0) as usize, &a)));
        let me = self.clone();
        g.on_stage_body_edited(move |i, t| me.builder_edit(|b| b.body_edited(i.max(0) as usize, &t)));
        let me = self.clone();
        g.on_stage_form_edited(move |i, t| me.builder_edit(|b| b.form_edited(i.max(0) as usize, &t)));
        let me = self.clone();
        g.on_form_edit(move |row, field, value| me.builder_edit(|b| {
            let Some(i) = b.selected else { return false };
            b.struct_edit(i, |f| forms::edit(f, row.max(0) as usize, &field, &value))
        }));
        let me = self.clone();
        g.on_form_add(move |what| me.builder_edit(|b| {
            let Some(i) = b.selected else { return false };
            b.struct_edit(i, |f| forms::add(f, &what))
        }));
        let me = self.clone();
        g.on_form_remove(move |row| me.builder_edit(|b| {
            let Some(i) = b.selected else { return false };
            b.struct_edit(i, |f| forms::remove(f, row.max(0) as usize))
        }));
        let me = self.clone();
        g.on_stage_rename(move |i, name| me.builder_edit(|b| b.rename(i.max(0) as usize, &name)));
        let me = self.clone();
        g.on_next_step(move |k| me.builder_edit(|b| b.add_step(k.max(0) as usize)));
        let me = self.clone();
        g.on_builder_dismiss(move || me.builder_edit(|b| {
            b.discarded = 0;
            false
        }));
        let me = self.clone();
        g.on_copy_pipeline(move || {
            let Some(id) = me.active_id() else { return };
            let Some(text) = me.with_tab(id, |t| {
                t.builder.copied = true;
                pipeline_to_json(&t.builder.stages)
            }) else {
                return;
            };
            me.b.with_ui(|ui| ui.invoke_copy_text(text.into()));
            me.refresh();
        });
        let me = self.clone();
        g.on_stage_select(move |i| me.stage_select(i.max(0) as usize));
        let me = self.clone();
        g.on_match_chip_edited(move |i, field, op, value| me.chip_edit(|chips| {
            let Some(c) = chips.get_mut(i.max(0) as usize) else { return };
            let Some(op) = op_of(&op) else { return };
            c.field = field.to_string();
            c.op = op;
            c.values = match op {
                ChipOp::Exists | ChipOp::NotExists => Vec::new(),
                ChipOp::In => value.split(',').map(|v| v.trim()).filter(|v| !v.is_empty()).map(value_json).collect(),
                _ => vec![value_json(&value)],
            };
        }));
        let me = self.clone();
        g.on_match_chip_add(move || me.chip_edit(|chips| chips.push(Chip::new("field", ChipOp::Eq, vec!["\"value\"".into()]))));
        let me = self.clone();
        g.on_match_chip_remove(move |i| me.chip_edit(|chips| {
            let i = i.max(0) as usize;
            if i < chips.len() {
                chips.remove(i);
            }
        }));
    }

    /// Re-parses the editor text into the shown tab's cards (switching to Builder).
    pub(in crate::controllers::query) fn builder_sync_from_script(self: &Arc<Self>, id: u64) {
        let text = editor::text(id);
        let changed = self.with_tab(id, |t| {
            let before = t.builder.stages.clone();
            t.builder.sync(&text, now_ms());
            first_change(&before, &t.builder.stages).is_some() || t.builder.counts.is_empty()
        });
        if changed == Some(true) {
            self.builder_after_edit(id, 0);
        }
    }

    /// Applies a card edit to the shown tab; when the stages changed, regenerates the script and
    /// recounts from the first changed card.
    fn builder_edit(self: &Arc<Self>, f: impl FnOnce(&mut Builder) -> bool) {
        let Some(id) = self.active_id() else { return };
        let out = self.with_tab(id, |t| {
            let before = t.builder.stages.clone();
            let sel_before = t.builder.selected;
            let changed = f(&mut t.builder);
            let from = first_change(&before, &t.builder.stages);
            let script = (changed || from.is_some()).then(|| t.builder.regenerate());
            (script, from, sel_before != t.builder.selected)
        });
        let Some((script, from, reselected)) = out else { return };
        if let Some(script) = script {
            // Never call into the editor with the state locked: it reports the change back.
            editor::set_text(id, &script);
        }
        if let Some(from) = from {
            self.builder_after_edit(id, from);
        } else if reselected {
            self.builder_preview_selected(id);
        }
        self.refresh();
    }

    /// After a change at `from`: stale outputs / counts from there on, recount (debounced), load the
    /// index lists the warnings need, re-preview the selection and reload its field suggestions.
    fn builder_after_edit(self: &Arc<Self>, id: u64, from: usize) {
        self.with_tab(id, |t| t.builder.invalidate_from(from));
        self.builder_counts(id, from);
        self.builder_indexes(id);
        self.builder_preview_selected(id);
    }

    fn builder_counts(self: &Arc<Self>, id: u64, from: usize) {
        let Some((session, db, coll, seq, jobs)) = self.with_tab(id, |t| {
            let (seq, jobs) = t.builder.begin_counts(from);
            (t.session.clone(), t.db.clone(), t.builder.coll.clone(), seq, jobs)
        }) else {
            return;
        };
        if db.is_empty() || coll.is_empty() || jobs.is_empty() {
            return;
        }
        let timeout = self.timeout_ms().min(COUNT_TIMEOUT_MS);
        self.builder_count_step(id, seq, Arc::new((session, db, coll)), jobs, 0, timeout);
    }

    /// Counts card `k` of `jobs`, then the next one (each result shows as it arrives).
    fn builder_count_step(self: &Arc<Self>, id: u64, seq: u64, ns: Arc<(String, String, String)>, jobs: Vec<(String, String)>, k: usize, timeout: u64) {
        let Some((stage_id, pipeline)) = jobs.get(k).cloned() else { return };
        let (core, me, me2, ns2) = (self.b.core.clone(), self.clone(), self.clone(), ns.clone());
        self.b.run(
            async move {
                if k == 0 {
                    tokio::time::sleep(Duration::from_millis(COUNT_DEBOUNCE_MS)).await;
                }
                if me2.with_tab(id, |t| t.builder.count_seq) != Some(seq) {
                    return None; // superseded by a newer edit
                }
                let (s, d, c) = (*ns2).clone();
                Some(query::aggregate_count(s, d, c, pipeline, Some(timeout), core.state::<AppState>()).await)
            },
            move |_, res| {
                let Some(res) = res else { return };
                let current = me.with_tab(id, |t| {
                    if t.builder.count_seq != seq {
                        return false;
                    }
                    t.builder.counts.insert(stage_id, res.map_or(Count::Error, Count::Docs));
                    true
                });
                if current == Some(true) {
                    me.refresh();
                    me.builder_count_step(id, seq, ns, jobs, k + 1, timeout);
                }
            },
        );
    }

    fn builder_indexes(self: &Arc<Self>, id: u64) {
        let Some((session, db, wanted)) = self.with_tab(id, |t| (t.session.clone(), t.db.clone(), t.builder.missing_indexes())) else { return };
        if db.is_empty() {
            return;
        }
        for coll in wanted {
            let (core, s, d, c) = (self.b.core.clone(), session.clone(), db.clone(), coll.clone());
            let me = self.clone();
            self.b.run(async move { index::list_indexes(s, d, c, core.state::<AppState>()).await }, move |_, res| {
                // Unreadable: stays "unknown" (no warning), as 0.6.0's ignored failure.
                if let Ok(raw) = res {
                    me.with_tab(id, |t| t.builder.set_indexes(&coll, &raw));
                    me.refresh();
                }
            });
        }
    }

    /// Field suggestions for the input of stage `at` (FieldPicker): the sampled output of the stage
    /// before it, or the collection for the first stage (0.6.0 `fieldsAt`).
    fn builder_load_fields(self: &Arc<Self>, id: u64, at: usize) {
        let Some(job) = self.with_tab(id, |t| {
            let b = &mut t.builder;
            b.fields_seq += 1;
            let key = b.input_key(at);
            if let Some(docs) = b.outputs.get(&key).cloned() {
                b.set_fields(at, &docs);
                return None;
            }
            let pipeline = b.prefix_json(at.checked_sub(1))?.0;
            Some((t.session.clone(), t.db.clone(), b.coll.clone(), pipeline, key, b.fields_seq))
        }) else {
            return self.refresh();
        };
        let Some((session, db, coll, pipeline, key, seq)) = job else { return self.refresh() };
        if db.is_empty() || coll.is_empty() {
            return;
        }
        let (core, timeout) = (self.b.core.clone(), self.timeout_ms());
        let me = self.clone();
        self.b.run(
            async move {
                query::aggregate(session, db, coll, pipeline, Some(0), Some(PREVIEW_SAMPLE_SIZE), Some(timeout), core.clone(), core.state::<AppState>())
                    .await
                    .map(|docs| docs.iter().filter_map(|d| serde_json::from_str::<Doc>(d.get()).ok()).collect::<Vec<Doc>>())
            },
            move |_, res| {
                let Ok(docs) = res else { return }; // no suggestions, as 0.6.0
                me.with_tab(id, |t| {
                    t.builder.outputs.insert(key, docs.clone());
                    if t.builder.fields_seq == seq {
                        t.builder.set_fields(at, &docs);
                    }
                });
                me.refresh();
            },
        );
    }

    fn builder_load_fields_at_end(self: &Arc<Self>) {
        let Some(id) = self.active_id() else { return };
        let Some(end) = self.with_tab(id, |t| t.builder.stages.len()) else { return };
        self.builder_load_fields(id, end);
    }

    fn chip_edit(self: &Arc<Self>, f: impl FnOnce(&mut Vec<Chip>)) {
        self.builder_edit(|b| {
            let Some(i) = b.selected else { return false };
            let Some(mut chips) = b.chips(i) else { return false };
            f(&mut chips);
            b.set_chips(i, &chips)
        });
    }

    pub(in crate::controllers::query) fn builder_move_match_first(self: &Arc<Self>, id: u64) -> bool {
        let script = self.with_tab(id, |t| t.builder.move_match_first().then(|| t.builder.regenerate())).flatten();
        match script {
            Some(s) => {
                editor::set_text(id, &s);
                self.builder_after_edit(id, 0);
                true
            }
            None => false,
        }
    }

    /// Selecting a card previews the pipeline through it; selecting it again shows the run's result.
    fn stage_select(self: &Arc<Self>, i: usize) {
        let Some(id) = self.active_id() else { return };
        let Some(deselect) = self.with_tab(id, |t| {
            let deselect = t.builder.selected == Some(i);
            t.builder.selected = if deselect { None } else { Some(i) };
            deselect
        }) else {
            return;
        };
        if deselect {
            return self.clear_preview();
        }
        self.builder_preview_selected(id);
        self.refresh();
    }

    /// Previews the pipeline through the selected card and loads its field suggestions.
    fn builder_preview_selected(self: &Arc<Self>, id: u64) {
        let Some(Some((session, db, coll, pipeline, seq, i))) = self.with_tab(id, |t| {
            let i = t.builder.selected?;
            t.builder.preview_seq += 1;
            t.preview_loading = false; // an older preview's answer is dropped
            Some((t.session.clone(), t.db.clone(), t.builder.coll.clone(), t.builder.preview_pipeline(i), t.builder.preview_seq, i))
        }) else {
            return;
        };
        self.builder_load_fields(id, i);
        let Some((pipeline, stage, of)) = pipeline else { return };
        if db.is_empty() || coll.is_empty() {
            return;
        }
        self.with_tab(id, |t| t.preview_loading = true);
        self.refresh();
        let (core, timeout) = (self.b.core.clone(), self.timeout_ms());
        let me = self.clone();
        self.b.run(
            async move {
                query::aggregate(session, db, coll, pipeline, Some(0), Some(PREVIEW_SAMPLE_SIZE), Some(timeout), core.clone(), core.state::<AppState>())
                    .await
                    .map(|docs| docs.iter().map(|d| d.get().to_string()).collect::<Vec<String>>())
                    .map_err(|e| Text::of_error(&e))
            },
            move |_, res| {
                if me.with_tab(id, |t| t.builder.preview_seq) != Some(seq) {
                    return;
                }
                me.with_tab(id, |t| t.preview_loading = false);
                match res {
                    Ok(rows) => {
                        me.with_tab(id, |t| {
                            if let Some(s) = t.builder.stages.get(i) {
                                let docs = rows.iter().filter_map(|r| serde_json::from_str::<Doc>(r).ok()).collect();
                                t.builder.outputs.insert(s.id.clone(), docs);
                            }
                        });
                        me.show_preview(id, rows, stage, of)
                    }
                    Err(e) => {
                        me.with_tab(id, |t| t.error = Some(e));
                        me.refresh();
                    }
                }
            },
        );
    }

    /// The preview temporarily replaces the result; the run's own result comes back on
    /// `clear_preview` (never by re-running).
    pub fn show_preview(self: &Arc<Self>, id: u64, rows: Vec<String>, stage: usize, of: usize) {
        self.with_tab(id, |t| {
            if t.preview_stash.is_none() {
                t.preview_stash = Some(t.result.clone());
            }
            t.result = ResultSnapshot { mode: Some(DisplayMode::GridReadonly), total: rows.len(), ..Default::default() };
            t.preview = Some((stage, of));
        });
        grid::set_preview_rows(id, &rows);
        self.refresh();
    }

    pub(in crate::controllers::query) fn clear_preview(self: &Arc<Self>) {
        let Some(id) = self.active_id() else { return };
        let restored = self.with_tab(id, |t| {
            t.builder.selected = None;
            t.preview = None;
            match t.preview_stash.take() {
                Some(s) => {
                    t.result = s;
                    true
                }
                None => false,
            }
        });
        if restored == Some(true) {
            grid::restore_rows(id);
        }
        self.refresh();
    }

    pub(in crate::controllers::query) fn push_builder(&self, ui: &AppWindow, t: &Tab) {
        let g = ui.global::<QueryUi>();
        let b = &t.builder;
        g.set_stages(ModelRc::new(VecModel::from(b.rows(now_ms()))));
        g.set_builder_parse_error(b.parse_error);
        g.set_builder_discarded(b.discarded as i32);
        g.set_builder_coll(b.coll.as_str().into());
        g.set_selected_stage(b.selected.map_or(-1, |i| i as i32));
        g.set_pipeline_copied(b.copied);
        let next: Vec<slint::SharedString> = if b.parse_error { Vec::new() } else { b.next_steps().into_iter().map(|s| s.label.into()).collect() };
        g.set_next_steps(ModelRc::new(VecModel::from(next)));
        g.set_has_stage_clipboard(lock(&CLIPBOARD).is_some());
        let (stage, of) = t.preview.unwrap_or((0, 0));
        g.set_preview_stage(stage as i32);
        g.set_preview_of(of as i32);
        let chips = b.selected.and_then(|i| b.chips(i).map(|c| (i, c)));
        g.set_match_stage(chips.as_ref().map_or(-1, |(i, _)| *i as i32));
        let rows: Vec<MatchChipRow> = chips
            .map(|(_, c)| c)
            .unwrap_or_default()
            .iter()
            .map(|c| MatchChipRow {
                field: c.field.as_str().into(),
                op: c.op.as_str().into(),
                value: c.values.iter().map(|v| value_text(v)).collect::<Vec<_>>().join(", ").into(),
            })
            .collect();
        g.set_match_chips(ModelRc::new(VecModel::from(rows)));
        // Structured form of the selected card.
        let form = b.selected.and_then(|i| b.form_model(i).filter(|f| !forms::kind_of(f).is_empty()).map(|f| (i, f)));
        let (check, frows) = form.as_ref().map(|(_, f)| forms::rows(f)).unwrap_or_default();
        g.set_form_stage(form.as_ref().map_or(-1, |(i, _)| *i as i32));
        g.set_form_check(check);
        g.set_form_rows(ModelRc::new(VecModel::from(
            frows
                .into_iter()
                .map(|r| FormRow { kind: r.kind.into(), a: r.a.into(), b: r.b.into(), c: r.c.into(), idx: r.idx, removable: r.removable })
                .collect::<Vec<_>>(),
        )));
        // Field suggestions: for the selected card's input, or the end (template questions).
        let target = if b.tpl.is_some() { Some(b.stages.len()) } else { b.selected };
        let fields: &[FieldInfo] = if target.is_some() && b.fields_at == target { &b.fields } else { &[] };
        g.set_stage_fields(crate::controllers::suggest::fields(fields));
        let colls = self.sessions.coll_context(&t.session, &t.db).map(|c| c.2).unwrap_or_default();
        g.set_builder_collections(crate::controllers::suggest::labels(&colls));
        // Template questions.
        g.set_tpl_picked(b.tpl.as_ref().map_or(-1, |(i, _)| *i as i32));
        let qs: Vec<TplQuestion> = b
            .tpl
            .as_ref()
            .map(|(i, answers)| {
                template_questions(TEMPLATES[*i])
                    .iter()
                    .zip(answers)
                    .map(|((k, kind), v)| TplQuestion { key: (*k).into(), kind: (*kind).into(), value: v.as_str().into() })
                    .collect()
            })
            .unwrap_or_default();
        g.set_tpl_questions(ModelRc::new(VecModel::from(qs)));
        g.set_tpl_ready(b.tpl_ready());
    }
}
