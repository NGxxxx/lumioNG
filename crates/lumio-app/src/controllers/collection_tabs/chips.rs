//! Filter chips of a collection tab (0.6.0 `FilterChips` / `ChipEditor` / `collectionFilter.setChips`):
//! quick-syntax input, add / edit / remove / "or"-join conditions, Chips ↔ JSON mode, filter history
//! with pins.

use std::sync::Arc;

use lumio_domain::field_info::{field_infos, FieldInfo};
use lumio_domain::filter_chips::{chips_from_filter, filter_from_chips, join_or, parse_quick_chip, Chip};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::{menu_heading, menu_row, now_ms, CollectionTabs, MenuCtx};
use crate::bridge::lock;
use crate::controllers::collection_chips::{self as ch, ChipEditor};
use crate::controllers::collection_toolbar::{self as tb, HISTORY_KEY};
use crate::controllers::grid_bridge::{self as gb, View};
use crate::msg::{msg, raw};
use crate::{AppWindow, CollUi, FieldSugg, GridMenuRow};

use crate::local_time::utc_offset_minutes as off;

impl CollectionTabs {
    /// What the chip editor and the chips know about the tab's fields: the loaded page's columns
    /// (typed from a sample, with presence) and whether an index leads with each.
    pub(super) fn field_infos(&self, id: u64) -> Vec<FieldInfo> {
        let indexed = lock(&self.st).tab(id).map(|t| t.indexed.clone()).unwrap_or_default();
        field_infos(&gb::export_columns(id), &indexed)
    }

    /// Replaces the filter with these chips and applies it at once (0.6.0 `setChips`).
    pub(super) fn set_chips(self: &Arc<Self>, id: u64, chips: &[Chip]) {
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            let text = filter_from_chips(chips, now_ms(), &off);
            t.drafts.filter = if text == "{}" { String::new() } else { text };
        }
        self.run(id);
    }

    fn applied_chips(&self, id: u64) -> Option<Vec<Chip>> {
        let filter = lock(&self.st).tab(id).map(|t| t.filter.clone())?;
        chips_from_filter(if filter.is_empty() { "{}" } else { &filter })
    }

    pub(super) fn remove_chip(self: &Arc<Self>, id: u64, index: usize) {
        let Some(mut chips) = self.applied_chips(id) else { return };
        if index >= chips.len() {
            return;
        }
        chips.remove(index);
        self.set_chips(id, &chips);
    }

    pub(super) fn join_or_chips(self: &Arc<Self>, id: u64, index: usize) {
        let Some(chips) = self.applied_chips(id) else { return };
        let next = join_or(&chips, index);
        if next != chips {
            self.set_chips(id, &next);
        }
    }

    /// Chips ↔ JSON. Switching to JSON shows the applied filter as text.
    pub(super) fn set_filter_mode(&self, id: u64, mode: u8) {
        if let Some(t) = lock(&self.st).tab(id) {
            if mode == 1 {
                t.drafts.filter = t.filter.clone();
            }
            t.filter_mode = mode;
            t.editor = None;
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    pub(super) fn quick_edited(&self, id: u64, text: &str) {
        let was = lock(&self.st).tab(id).map(|t| {
            t.quick = text.to_string();
            std::mem::replace(&mut t.quick_error, false)
        });
        if was == Some(true) {
            self.b.with_ui(|ui| ui.global::<CollUi>().set_quick_error(false));
        }
    }

    /// Enter in the quick input: `status:shipped` adds a chip; a bare known field (or nothing) opens
    /// the editor; anything else marks the input.
    pub(super) fn quick_accepted(self: &Arc<Self>, id: u64, text: &str) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return self.open_editor(id, None);
        }
        let fields = self.field_infos(id);
        let ty = |p: &str| ch::type_of(&fields, p);
        if let Some(chip) = parse_quick_chip(&text, &ty, &off) {
            let mut chips = self.applied_chips(id).unwrap_or_default();
            chips.push(chip);
            if let Some(t) = lock(&self.st).tab(id) {
                t.quick.clear();
            }
            return self.set_chips(id, &chips);
        }
        if fields.iter().any(|f| f.path == text) {
            self.open_editor(id, None);
            if let Some(e) = lock(&self.st).tab(id).and_then(|t| t.editor.as_mut()) {
                e.set_field_text(&text);
                e.accept_field(&fields);
            }
            if let Some(t) = lock(&self.st).tab(id) {
                t.quick.clear();
            }
            return self.b.with_ui(|ui| self.push(ui));
        }
        if let Some(t) = lock(&self.st).tab(id) {
            t.quick_error = true;
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    /// Backspace in the empty quick input removes the last chip.
    pub(super) fn quick_backspace(self: &Arc<Self>, id: u64) {
        let Some(mut chips) = self.applied_chips(id) else { return };
        if chips.pop().is_some() {
            self.set_chips(id, &chips);
        }
    }

    /// Opens the condition editor: adding (`None`) or editing chip `index`.
    pub(super) fn open_editor(&self, id: u64, index: Option<usize>) {
        let init = index.and_then(|i| self.applied_chips(id)?.get(i).cloned());
        if index.is_some() && init.is_none() {
            return;
        }
        if let Some(t) = lock(&self.st).tab(id) {
            t.editor = Some(ChipEditor::new(index, init, &off));
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    /// Runs `f` on the open editor, then refreshes the window.
    fn with_editor(&self, id: u64, f: impl FnOnce(&mut ChipEditor, &[FieldInfo])) {
        let fields = self.field_infos(id);
        let found = lock(&self.st).tab(id).and_then(|t| t.editor.as_mut()).map(|e| f(e, &fields)).is_some();
        if found {
            self.b.with_ui(|ui| self.push(ui));
        }
    }

    pub(super) fn editor_event(self: &Arc<Self>, id: u64, ev: EditorEvent) {
        match ev {
            EditorEvent::Field(t) => self.with_editor(id, |e, _| e.set_field_text(&t)),
            EditorEvent::AcceptField => self.with_editor(id, |e, f| e.accept_field(f)),
            EditorEvent::Pick(p) => self.with_editor(id, |e, f| e.pick_field(f, &p)),
            EditorEvent::Op(o) => {
                if let Some(op) = ch::op_from_str(&o) {
                    self.with_editor(id, |e, _| e.set_op(op));
                }
            }
            EditorEvent::Value(i, t) => self.with_editor(id, |e, _| if i == 2 { e.set_list(&t) } else { e.set_slot(i, &t) }),
            EditorEvent::Days(n) => self.with_editor(id, |e, _| e.quick_days(n)),
            EditorEvent::Known(v) => self.with_editor(id, |e, _| e.pick_known(&v)),
            EditorEvent::Cancel => {
                if let Some(t) = lock(&self.st).tab(id) {
                    t.editor = None;
                }
                self.b.with_ui(|ui| self.push(ui));
            }
            EditorEvent::Apply => self.apply_editor(id),
        }
    }

    fn apply_editor(self: &Arc<Self>, id: u64) {
        let fields = self.field_infos(id);
        let field = lock(&self.st).tab(id).and_then(|t| t.editor.as_ref().map(|e| e.field.trim().to_string())).unwrap_or_default();
        let known = gb::known_values(id, &field, ch::KNOWN_VALUES_MAX);
        let saved = {
            let mut st = lock(&self.st);
            let Some(e) = st.tab(id).and_then(|t| t.editor.as_mut()) else { return };
            e.save(&fields, &known, &off).map(|c| (e.index, c))
        };
        match saved {
            Ok((index, chip)) => {
                let mut chips = self.applied_chips(id).unwrap_or_default();
                match index {
                    Some(i) if i < chips.len() => chips[i] = chip,
                    _ => chips.push(chip),
                }
                if let Some(t) = lock(&self.st).tab(id) {
                    t.editor = None;
                }
                self.set_chips(id, &chips);
            }
            Err(_) => self.b.with_ui(|ui| self.push(ui)),
        }
    }

    /// Pushes the chips, mode and editor of tab `id` (part of `push`). UI thread.
    pub(super) fn push_chips(&self, ui: &AppWindow, id: u64) {
        let fields = self.field_infos(id);
        let g = ui.global::<CollUi>();
        let lang = ui.get_language_key().to_string();
        let mut st = lock(&self.st);
        let Some(t) = st.tab(id) else { return };
        let applied = if t.filter.is_empty() { "{}".to_string() } else { t.filter.clone() };
        let chips = chips_from_filter(&applied);
        let rows: Vec<crate::ChipRow> = chips
            .clone()
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let p = lumio_domain::chip_text::chip_parts(c, &off);
                let next = chips.as_ref().and_then(|cs| cs.get(i + 1));
                crate::ChipRow {
                    field: p.field.into(),
                    op: msg(&ch::op_label_key(p.op, ch::type_of(&fields, &c.field)), &[]),
                    value: p.value.into(),
                    slow: ch::slow_hint(&fields, t.total, &c.field),
                    or_next: next.is_some_and(|n| lumio_domain::filter_chips::can_join_or(c, n)),
                }
            })
            .collect();
        g.set_chips(ModelRc::new(VecModel::from(rows)));
        g.set_chips_ok(chips.is_some());
        let draft = if t.drafts.filter.trim().is_empty() { "{}" } else { t.drafts.filter.trim() };
        // Mongosh syntax is read as JSON first (0.6.0 checked the raw text only).
        g.set_draft_chips_ok(lumio_domain::filter::parse_filter(draft).ok().and_then(|j| chips_from_filter(&j)).is_some());
        g.set_filter_mode(i32::from(t.filter_mode));
        g.set_zero_result(t.total == 0 && !t.filter.is_empty() && !t.loading && t.loaded_once);
        g.set_quick_text(t.quick.as_str().into());
        g.set_quick_error(t.quick_error);
        let Some(e) = t.editor.as_ref() else {
            g.set_ce_open(false);
            return;
        };
        g.set_ce_open(true);
        g.set_ce_adding(e.index.is_none());
        g.set_ce_field(e.field.as_str().into());
        g.set_ce_field_open(e.field_open);
        let presence = |pct: &str| crate::msg::text_now(&lang, "chips_presence", &[pct]);
        let sugg: Vec<FieldSugg> = ch::suggestions(&fields, &e.field).into_iter().map(|f| FieldSugg { path: f.path.as_str().into(), meta: ch::suggestion_meta(f, presence).into() }).collect();
        g.set_ce_suggestions(ModelRc::new(VecModel::from(sugg)));
        let ty = e.ty(&fields);
        let ops = e.ops(&fields);
        let values: Vec<SharedString> = ops.iter().map(|o| o.as_str().into()).collect();
        let labels: Vec<SharedString> = ops.iter().map(|o| crate::msg::text_now(&lang, &ch::op_label_key(*o, ty), &[]).into()).collect();
        g.set_ce_op_values(ModelRc::new(VecModel::from(values)));
        g.set_ce_op_labels(ModelRc::new(VecModel::from(labels)));
        g.set_ce_op(e.op.map(|o| o.as_str()).unwrap_or_default().into());
        g.set_ce_count(match e.count() {
            lumio_domain::chip_text::ValueCount::Zero => 0,
            lumio_domain::chip_text::ValueCount::One => 1,
            lumio_domain::chip_text::ValueCount::Two => 2,
            lumio_domain::chip_text::ValueCount::Many => 3,
        });
        g.set_ce_v0(e.slot_raw(0).into());
        g.set_ce_v1(e.slot_raw(1).into());
        g.set_ce_list(e.list_raw.as_str().into());
        g.set_ce_date(ty == lumio_domain::field_info::ChipValueType::Date);
        g.set_ce_error(e.error.map(|k| msg(k, &[])).unwrap_or_default());
        let field = e.field.trim().to_string();
        let show_known = !e.field_open && !field.is_empty();
        drop(st);
        let known: Vec<SharedString> = if show_known {
            gb::known_values(id, &field, ch::KNOWN_VALUES_MAX).iter().take(12).map(|t| lumio_domain::chip_text::edit_value(t, &off).into()).collect()
        } else {
            Vec::new()
        };
        g.set_ce_known(ModelRc::new(VecModel::from(known)));
    }

    /// The recent-filters menu: condition labels, age, pin buttons, clear.
    pub(super) fn open_history(&self, id: u64, x: f32, y: f32) {
        let Some(ns) = lock(&self.st).tab(id).map(|t| t.ns()) else { return };
        let entries = tb::load_history(self.prefs.get(HISTORY_KEY).as_deref(), &ns);
        let fields = self.field_infos(id);
        let lang = self.b.ui.upgrade().map(|ui| ui.get_language_key().to_string()).unwrap_or_default();
        let now = now_ms();
        let mut rows = vec![menu_heading(msg("chips_history", &[]))];
        if entries.is_empty() {
            rows.push(menu_row(msg("chips_history_empty", &[]), "", false));
        } else {
            rows.extend(entries.iter().enumerate().map(|(i, e)| {
                let label = ch::history_label(&e.text, &fields, |k| crate::msg::text_now(&lang, k, &[]), &off);
                GridMenuRow { label: raw(format!("{label}   {}", ch::ago(e.at, now))), id: format!("hist:{i}").into(), enabled: true, heading: false, pin: if e.pinned { 2 } else { 1 }, sub: false, child: false, check: 0 }
            }));
            rows.push(menu_row(msg("chips_history_clear", &[]), "hist_clear", true));
        }
        self.show_menu(MenuCtx { tab: id, view: View::Table, row: None, path: None, cell: None }, rows, x, y);
    }

    /// Pin button of a history row: toggles the pin and reopens the menu.
    pub(super) fn menu_pin(&self, action: &str) {
        let Some(ctx) = lock(&self.st).menu.clone() else { return };
        let Some(i) = action.strip_prefix("hist:").and_then(|n| n.parse::<usize>().ok()) else { return };
        let Some(ns) = lock(&self.st).tab(ctx.tab).map(|t| t.ns()) else { return };
        let stored = self.prefs.get(HISTORY_KEY);
        let list = tb::load_history(stored.as_deref(), &ns);
        let Some(e) = list.get(i) else { return };
        let next = ch::set_pinned(&list, &e.text, !e.pinned);
        self.prefs.set(HISTORY_KEY, &tb::save_history(stored.as_deref(), &ns, &next));
        let (x, y) = crate::controllers::grid_menu::anchor(&self.b.ui);
        self.open_history(ctx.tab, x, y);
    }
}

/// A chip editor input event (`CollUi.ce-*` callbacks).
pub enum EditorEvent {
    Field(String),
    AcceptField,
    Pick(String),
    Op(String),
    Value(usize, String),
    Days(u32),
    Known(String),
    Cancel,
    Apply,
}
