//! Filter chip editing of a collection tab (0.6.0 `ChipEditor.svelte` + `FilterChips.svelte` logic +
//! `chipOpLabel.ts`): the add / edit-condition form state, the operator labels, field hints and the
//! filter-history menu labels. UI-free; `collection_tabs` owns the instances and the window glue.

use lumio_domain::chip_text::{chip_parts, edit_value, value_count_for, value_text_for, ValueCount};
use lumio_domain::field_info::{ChipValueType, FieldInfo};
use lumio_domain::filter_chips::{chips_from_filter, ops_for_type, Chip, ChipOp};
use lumio_domain::filter_history::FilterHistoryEntry;
use lumio_domain::local_time::OffsetFn;
use serde_json::Value;

/// Collections at least this large get the "no index — may be slow" dot on chips (0.6.0
/// `SLOW_FIELD_MIN_DOCS`).
pub const SLOW_FIELD_MIN_DOCS: usize = 100_000;
/// Distinct values offered for a field (0.6.0 `valuesFor`: `distinctValueTexts(docs, path, 20)`).
pub const KNOWN_VALUES_MAX: usize = 20;
/// Field suggestions listed (0.6.0 `suggestions.slice(0, 12)`).
const SUGGESTIONS_MAX: usize = 12;

/// Message key of an operator for a field type (0.6.0 `chipOpLabel`: "is" / "is not" read better
/// than "=" / "≠" for text-like values).
pub fn op_label_key(op: ChipOp, ty: ChipValueType) -> String {
    let wordy = matches!(ty, ChipValueType::String | ChipValueType::ObjectId | ChipValueType::Unknown);
    match op {
        ChipOp::Eq if wordy => "chip_op_is".into(),
        ChipOp::Ne if wordy => "chip_op_isnot".into(),
        _ => format!("chip_op_{}", op.as_str()),
    }
}

pub fn op_from_str(s: &str) -> Option<ChipOp> {
    use ChipOp::*;
    [Eq, Ne, Contains, StartsWith, In, Exists, NotExists, Gt, Gte, Lt, Lte, Between, LastDays, Before, After, Today, ElemMatch, Size, IsTrue, IsFalse].into_iter().find(|o| o.as_str() == s)
}

pub fn type_of(fields: &[FieldInfo], path: &str) -> ChipValueType {
    fields.iter().find(|f| f.path == path).map_or(ChipValueType::Unknown, |f| f.ty)
}

/// "No index on this field" hint of a chip (0.6.0 `slowFieldHint`).
pub fn slow_hint(fields: &[FieldInfo], total: usize, path: &str) -> bool {
    total > SLOW_FIELD_MIN_DOCS && !fields.iter().any(|f| f.path == path && f.indexed)
}

/// Field suggestions for the typed text: paths containing it (case-insensitive), first 12.
pub fn suggestions<'a>(fields: &'a [FieldInfo], typed: &str) -> Vec<&'a FieldInfo> {
    let q = typed.trim().to_lowercase();
    fields.iter().filter(|f| f.path.to_lowercase().contains(&q)).take(SUGGESTIONS_MAX).collect()
}

/// `type · in N% of documents` (presence known) or just the type.
pub fn suggestion_meta(f: &FieldInfo, presence_text: impl Fn(&str) -> String) -> String {
    match f.presence {
        Some(p) => format!("{} · {}", f.ty.as_str(), presence_text(&format!("{}", (p * 100.0).round() as i64))),
        None => f.ty.as_str().to_string(),
    }
}

/// One value slot: the exact original JSON text until the user edits it (so editing the operator of
/// `n = 9007199254740993` never re-serializes the number).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Slot {
    pub raw: String,
    pub text: Option<String>,
}

/// The add / edit-condition form (0.6.0 ChipEditor).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChipEditor {
    /// Chip being edited (`None`: adding).
    pub index: Option<usize>,
    pub init: Option<Chip>,
    pub field: String,
    /// The field suggestions are showing (no operator / value inputs yet).
    pub field_open: bool,
    pub op: Option<ChipOp>,
    pub slots: Vec<Slot>,
    pub list_raw: String,
    init_list: String,
    /// Message key of the last validation error.
    pub error: Option<&'static str>,
}

impl ChipEditor {
    pub fn new(index: Option<usize>, init: Option<Chip>, off: OffsetFn) -> ChipEditor {
        let slots = init.as_ref().map(|c| c.values.iter().map(|t| Slot { raw: edit_value(t, off), text: Some(t.clone()) }).collect()).unwrap_or_default();
        let init_list = init.as_ref().filter(|c| c.op == ChipOp::In).map(|c| c.values.iter().map(|t| edit_value(t, off)).collect::<Vec<_>>().join(", ")).unwrap_or_default();
        ChipEditor {
            index,
            field: init.as_ref().map(|c| c.field.clone()).unwrap_or_default(),
            field_open: init.is_none(),
            op: init.as_ref().map(|c| c.op),
            slots,
            list_raw: init_list.clone(),
            init_list,
            init,
            error: None,
        }
    }

    pub fn ty(&self, fields: &[FieldInfo]) -> ChipValueType {
        type_of(fields, self.field.trim())
    }

    pub fn ops(&self, fields: &[FieldInfo]) -> &'static [ChipOp] {
        ops_for_type(self.ty(fields))
    }

    pub fn count(&self) -> ValueCount {
        self.op.map_or(ValueCount::Zero, value_count_for)
    }

    pub fn set_field_text(&mut self, text: &str) {
        self.field = text.to_string();
        self.field_open = true;
    }

    pub fn pick_field(&mut self, fields: &[FieldInfo], path: &str) {
        self.field = path.to_string();
        self.field_open = false;
        let ops = ops_for_type(type_of(fields, path));
        if self.op.is_none_or(|o| !ops.contains(&o)) {
            self.op = ops.first().copied();
        }
        self.error = None;
    }

    /// Enter in the field: the exact field, else the first suggestion, else the typed text with the
    /// untyped operators.
    pub fn accept_field(&mut self, fields: &[FieldInfo]) {
        let typed = self.field.trim().to_string();
        if typed.is_empty() {
            return;
        }
        if fields.iter().any(|f| f.path == typed) {
            return self.pick_field(fields, &typed);
        }
        if let Some(first) = suggestions(fields, &typed).first().map(|f| f.path.clone()) {
            return self.pick_field(fields, &first);
        }
        self.field_open = false;
        self.field = typed;
        if self.op.is_none() {
            self.op = ops_for_type(ChipValueType::Unknown).first().copied();
        }
    }

    pub fn set_op(&mut self, op: ChipOp) {
        self.op = Some(op);
        self.error = None;
    }

    pub fn set_slot(&mut self, i: usize, raw: &str) {
        if self.slots.len() <= i {
            self.slots.resize(i + 1, Slot::default());
        }
        self.slots[i] = Slot { raw: raw.to_string(), text: None };
        self.error = None;
    }

    pub fn slot_raw(&self, i: usize) -> String {
        self.slots.get(i).map(|s| s.raw.clone()).unwrap_or_default()
    }

    pub fn set_list(&mut self, raw: &str) {
        self.list_raw = raw.to_string();
        self.error = None;
    }

    /// "Last 7 / 30 days".
    pub fn quick_days(&mut self, n: u32) {
        self.op = Some(ChipOp::LastDays);
        self.slots = vec![Slot { raw: n.to_string(), text: None }];
    }

    /// A known value picked: fills the list (appended) or the first slot.
    pub fn pick_known(&mut self, shown: &str) {
        if self.count() == ValueCount::Many {
            let mut parts: Vec<String> = self.list_raw.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
            if !parts.iter().any(|p| p == shown) {
                parts.push(shown.to_string());
            }
            self.list_raw = parts.join(", ");
        } else {
            self.set_slot(0, shown);
        }
        self.error = None;
    }

    fn known_text(&self, shown: &str, known: &[String], off: OffsetFn) -> Option<String> {
        self.init.iter().flat_map(|c| c.values.iter()).chain(known.iter()).find(|t| edit_value(t, off) == shown).cloned()
    }

    fn slot_text(&self, i: usize, ty: ChipValueType, known: &[String], off: OffsetFn) -> Option<String> {
        let s = self.slots.get(i)?;
        if let Some(t) = &s.text {
            return Some(t.clone());
        }
        let raw = s.raw.trim();
        match self.op? {
            ChipOp::LastDays | ChipOp::Size => (!raw.is_empty() && raw.chars().all(|c| c.is_ascii_digit())).then(|| raw.to_string()),
            ChipOp::Contains | ChipOp::StartsWith => (!raw.is_empty()).then(|| Value::String(raw.to_string()).to_string()),
            // The end of a date range covers that whole day.
            op => self.known_text(&s.raw, known, off).or_else(|| value_text_for(ty, &s.raw, op == ChipOp::Between && i == 1, off)),
        }
    }

    /// Apply: the chip, or the message key of an invalid value. `known`: distinct value texts seen
    /// for the field.
    pub fn save(&mut self, fields: &[FieldInfo], known: &[String], off: OffsetFn) -> Result<Chip, &'static str> {
        let field = self.field.trim().to_string();
        let Some(op) = self.op.filter(|_| !field.is_empty() && !self.field_open) else { return Err("") };
        let ty = type_of(fields, &field);
        let values: Vec<String> = match value_count_for(op) {
            ValueCount::Zero => Vec::new(),
            ValueCount::Many => {
                let untouched = self.init.as_ref().is_some_and(|c| c.op == ChipOp::In) && self.list_raw == self.init_list;
                let texts: Vec<Option<String>> = if untouched {
                    self.init.as_ref().map(|c| c.values.iter().cloned().map(Some).collect()).unwrap_or_default()
                } else {
                    self.list_raw.split(',').map(str::trim).filter(|p| !p.is_empty()).map(|p| self.known_text(p, known, off).or_else(|| value_text_for(ty, p, false, off))).collect()
                };
                if texts.is_empty() || texts.iter().any(Option::is_none) {
                    self.error = Some("chips_invalid_value");
                    return Err("chips_invalid_value");
                }
                texts.into_iter().flatten().collect()
            }
            c => {
                let n = if c == ValueCount::Two { 2 } else { 1 };
                let texts: Vec<Option<String>> = (0..n).map(|i| self.slot_text(i, ty, known, off)).collect();
                if texts.iter().any(Option::is_none) {
                    self.error = Some("chips_invalid_value");
                    return Err("chips_invalid_value");
                }
                texts.into_iter().flatten().collect()
            }
        };
        // An untouched `$lt` range end stays exclusive (never silently widened to `$lte`).
        let keep_exclusive = op == ChipOp::Between && self.init.as_ref().is_some_and(|c| c.op == ChipOp::Between && c.upper_exclusive) && self.slots.get(1).is_some_and(|s| s.text.is_some());
        let mut chip = Chip::new(field, op, values);
        chip.upper_exclusive = keep_exclusive;
        Ok(chip)
    }
}

/// History menu label (0.6.0 `historyLabel`): the conditions as `field op value · …`, else the text.
pub fn history_label(text: &str, fields: &[FieldInfo], op_text: impl Fn(&str) -> String, off: OffsetFn) -> String {
    match chips_from_filter(text) {
        Some(cs) if !cs.is_empty() => cs
            .iter()
            .map(|c| {
                let p = chip_parts(c, off);
                format!("{} {} {}", p.field, op_text(&op_label_key(p.op, type_of(fields, &p.field))), p.value).trim().to_string()
            })
            .collect::<Vec<_>>()
            .join(" · "),
        _ => text.to_string(),
    }
}

/// 0.6.0 `ago`: `12s`, `5m`, `3h`, `2d`.
pub fn ago(at: i64, now: i64) -> String {
    let s = ((now - at) as f64 / 1000.0).round().max(0.0) as i64;
    let r = |n: f64| n.round() as i64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", r(s as f64 / 60.0))
    } else if s < 86_400 {
        format!("{}h", r(s as f64 / 3600.0))
    } else {
        format!("{}d", r(s as f64 / 86_400.0))
    }
}

/// Pins or unpins the entry with the same normalized text (0.6.0 store `pin`).
pub fn set_pinned(list: &[FilterHistoryEntry], text: &str, pinned: bool) -> Vec<FilterHistoryEntry> {
    let key = lumio_domain::filter_history::normalize_filter(text);
    list.iter().map(|e| if lumio_domain::filter_history::normalize_filter(&e.text) == key { FilterHistoryEntry { pinned, ..e.clone() } } else { e.clone() }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(_: i64) -> i32 {
        0
    }
    fn fi(path: &str, ty: ChipValueType, presence: Option<f64>, indexed: bool) -> FieldInfo {
        FieldInfo { path: path.into(), ty, presence, indexed }
    }
    fn fields() -> Vec<FieldInfo> {
        vec![fi("status", ChipValueType::String, Some(1.0), true), fi("total", ChipValueType::Number, Some(0.5), false), fi("at", ChipValueType::Date, None, false), fi("_id", ChipValueType::ObjectId, None, true)]
    }

    #[test]
    fn operator_labels_are_wordy_for_text_like_values() {
        assert_eq!(op_label_key(ChipOp::Eq, ChipValueType::String), "chip_op_is");
        assert_eq!(op_label_key(ChipOp::Ne, ChipValueType::Unknown), "chip_op_isnot");
        assert_eq!(op_label_key(ChipOp::Eq, ChipValueType::Number), "chip_op_eq");
        assert_eq!(op_label_key(ChipOp::Gte, ChipValueType::Number), "chip_op_gte");
        assert_eq!(op_from_str("startsWith"), Some(ChipOp::StartsWith));
        assert_eq!(op_from_str("nope"), None);
    }

    #[test]
    fn slow_dot_only_on_big_collections_without_a_leading_index() {
        let f = fields();
        assert!(!slow_hint(&f, 10, "total"));
        assert!(slow_hint(&f, 200_000, "total"));
        assert!(!slow_hint(&f, 200_000, "status"));
    }

    // ChipEditor.test.ts cases.
    #[test]
    fn adding_picks_a_field_then_the_types_first_operator() {
        let f = fields();
        let mut e = ChipEditor::new(None, None, &utc);
        assert!(e.field_open);
        e.set_field_text("tot");
        assert_eq!(suggestions(&f, &e.field).iter().map(|s| s.path.as_str()).collect::<Vec<_>>(), ["total"]);
        e.accept_field(&f);
        assert_eq!((e.field.as_str(), e.op, e.field_open), ("total", Some(ChipOp::Eq), false));
        e.set_slot(0, "100");
        assert_eq!(e.save(&f, &[], &utc).unwrap(), Chip::new("total", ChipOp::Eq, vec!["100".into()]));
    }

    #[test]
    fn a_value_that_does_not_fit_the_type_is_refused() {
        let f = fields();
        let mut e = ChipEditor::new(None, None, &utc);
        e.pick_field(&f, "total");
        e.set_slot(0, "abc");
        assert_eq!(e.save(&f, &[], &utc), Err("chips_invalid_value"));
        assert_eq!(e.error, Some("chips_invalid_value"));
    }

    #[test]
    fn editing_keeps_the_original_value_text_until_typed_over() {
        let f = fields();
        let init = Chip::new("total", ChipOp::Eq, vec!["9007199254740993".into()]);
        let mut e = ChipEditor::new(Some(0), Some(init), &utc);
        assert!(!e.field_open);
        e.set_op(ChipOp::Gt);
        assert_eq!(e.save(&f, &[], &utc).unwrap().values, vec!["9007199254740993".to_string()]);
    }

    #[test]
    fn an_untouched_in_list_saves_its_original_values() {
        let f = fields();
        let init = Chip::new("status", ChipOp::In, vec!["\"a, b\"".into(), "\"c\"".into()]);
        let mut e = ChipEditor::new(Some(0), Some(init.clone()), &utc);
        assert_eq!(e.list_raw, "a, b, c");
        assert_eq!(e.save(&f, &[], &utc).unwrap().values, init.values);
        e.set_list("x, y");
        assert_eq!(e.save(&f, &[], &utc).unwrap().values, vec!["\"x\"".to_string(), "\"y\"".to_string()]);
    }

    #[test]
    fn contains_takes_the_literal_text_and_known_values_keep_their_json() {
        let f = fields();
        let mut e = ChipEditor::new(None, None, &utc);
        e.pick_field(&f, "status");
        e.set_op(ChipOp::Contains);
        e.set_slot(0, "ship");
        assert_eq!(e.save(&f, &[], &utc).unwrap().values, vec!["\"ship\"".to_string()]);
        e.set_op(ChipOp::Eq);
        e.pick_known("5");
        // "5" was seen as a string on the page: kept as "5", not read as a number.
        assert_eq!(e.save(&f, &["\"5\"".into()], &utc).unwrap().values, vec!["\"5\"".to_string()]);
    }

    #[test]
    fn date_presets_and_range_end_of_day() {
        let f = fields();
        let mut e = ChipEditor::new(None, None, &utc);
        e.pick_field(&f, "at");
        assert_eq!(e.op, Some(ChipOp::LastDays));
        e.quick_days(30);
        assert_eq!(e.save(&f, &[], &utc).unwrap(), Chip::new("at", ChipOp::LastDays, vec!["30".into()]));
        e.set_op(ChipOp::Between);
        e.set_slot(0, "2024-01-01");
        e.set_slot(1, "2024-01-31");
        let c = e.save(&f, &[], &utc).unwrap();
        assert!(c.values[1].contains("2024-01-31T23:59:59.999Z"), "{:?}", c.values);
        assert!(!c.upper_exclusive);
    }

    #[test]
    fn an_unknown_field_gets_the_untyped_operators() {
        let f = fields();
        let mut e = ChipEditor::new(None, None, &utc);
        e.set_field_text("zzz");
        e.accept_field(&f);
        assert_eq!((e.field_open, e.op), (false, Some(ChipOp::Eq)));
        assert_eq!(e.ops(&f), ops_for_type(ChipValueType::Unknown));
        e.set_op(ChipOp::Exists);
        assert_eq!(e.save(&f, &[], &utc).unwrap(), Chip::new("zzz", ChipOp::Exists, vec![]));
    }

    #[test]
    fn history_labels_ago_and_pinning() {
        let f = fields();
        let label = history_label(r#"{"status": "a", "total": {"$gt": 5}}"#, &f, |k| k.to_string(), &utc);
        assert_eq!(label, "status chip_op_is a · total chip_op_gt 5");
        assert_eq!(history_label(r#"{"$where": "1"}"#, &f, |k| k.to_string(), &utc), r#"{"$where": "1"}"#);
        assert_eq!(ago(0, 59_000), "59s");
        assert_eq!(ago(0, 90_000), "2m");
        assert_eq!(ago(0, 3 * 3_600_000), "3h");
        assert_eq!(ago(0, 49 * 3_600_000), "2d");
        let list = vec![FilterHistoryEntry { text: "{\"a\": 1}".into(), at: 1, pinned: false }, FilterHistoryEntry { text: "{\"b\":2}".into(), at: 2, pinned: false }];
        let next = set_pinned(&list, "{\"a\":1}", true);
        assert!(next[0].pinned && !next[1].pinned);
    }
}
