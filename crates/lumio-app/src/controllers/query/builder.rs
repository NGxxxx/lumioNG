//! Pipeline builder of a query tab (port of `pipelineTree.svelte.ts`): the `aggregate([...])` stages
//! as cards, synced with the script both ways (regenerated after every card edit; switching to
//! Builder re-parses a changed script).
//!
//! Every card shows its document count (pipeline through it + `$count`, debounced, recounted from
//! the first changed stage on, never past `$out` / `$merge`) and its warnings. The selected card
//! has a form (`builder_forms`) whose field inputs suggest the previous stage's output fields; a form
//! that does not build a valid body yet stays a draft. Cards share one clipboard across tabs.
//! Selecting a card previews the pipeline up to it. The `QueryTabs` side lives in `builder/ui.rs`.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use lumio_domain::doc::Doc;
use lumio_domain::field_info::{field_infos, indexed_leading_fields, FieldInfo};
use lumio_domain::filter_chips::{Chip, ChipOp};
use lumio_domain::pipeline_stages::{default_stage_body, new_stage_id, parse_pipeline_from_script, stages_to_script, StageEntry};
use lumio_domain::schema::{infer_schema, merge_columns};
use lumio_domain::stage_forms::match_form::{build_match, parse_match, summarize_match};
use lumio_domain::stage_forms::{build_stage_form, expand_template, next_steps, parse_stage_form, stage_warnings, summarize_stage_form, StageForm, Step, TemplateId, STAGE_CATEGORIES};
use serde_json::Value;

use super::builder_forms as forms;
use super::now_ms;
use crate::bridge::lock;
use crate::local_time::utc_offset_minutes as off;
use crate::msg::msg;
use crate::{AppWindow, FormRow, MatchChipRow, QueryUi, StageRow, TplQuestion};

mod ui;

const PREVIEW_SAMPLE_SIZE: i64 = 20;
/// Debounce of counts after an edit (0.6.0 `PREVIEW_DEBOUNCE_MS`).
const COUNT_DEBOUNCE_MS: u64 = 450;
/// Upper bound of one card count (0.6.0 `COUNT_TIMEOUT_MS`).
const COUNT_TIMEOUT_MS: u64 = 5000;
const WRITE_STAGES: &[&str] = &["$out", "$merge"];
/// Template order of the picker (labels are listed in the view).
const TEMPLATES: [TemplateId; 8] = [
    TemplateId::CountBy,
    TemplateId::TopN,
    TemplateId::SumPerMonth,
    TemplateId::Join,
    TemplateId::Duplicates,
    TemplateId::Latest,
    TemplateId::Distinct,
    TemplateId::CountPerDay,
];
/// Chip operators the `$match` form edits; other chips keep the stage on the JSON editor.
const FORM_OPS: [ChipOp; 11] =
    [ChipOp::Eq, ChipOp::Ne, ChipOp::Gt, ChipOp::Gte, ChipOp::Lt, ChipOp::Lte, ChipOp::In, ChipOp::Exists, ChipOp::NotExists, ChipOp::Contains, ChipOp::StartsWith];

/// The stage clipboard, shared by every query tab (0.6.0 module-level `clipboard`; not the OS one).
static CLIPBOARD: Mutex<Option<(String, Value)>> = Mutex::new(None);

fn op_of(s: &str) -> Option<ChipOp> {
    FORM_OPS.iter().copied().find(|o| o.as_str() == s)
}

/// The questions of a template (0.6.0 `TemplatePicker` `qs`): `(key, kind)`, kind = `field` |
/// `number` | `text` | `coll` (text with collection suggestions).
pub fn template_questions(id: TemplateId) -> &'static [(&'static str, &'static str)] {
    match id {
        TemplateId::CountBy | TemplateId::Duplicates | TemplateId::Distinct => &[("field", "field")],
        TemplateId::TopN => &[("field", "field"), ("n", "number")],
        TemplateId::SumPerMonth => &[("dateField", "field"), ("valueField", "field")],
        TemplateId::Join => &[("from", "coll"), ("localField", "field"), ("foreignField", "text"), ("as", "text")],
        TemplateId::Latest => &[("dateField", "field"), ("n", "number")],
        TemplateId::CountPerDay => &[("dateField", "field")],
    }
}

/// Document count of a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Count {
    Counting,
    Docs(u64),
    Error,
}

#[derive(Debug, Default)]
pub struct Builder {
    pub stages: Vec<StageEntry>,
    pub coll: String,
    pub parse_error: bool,
    /// Disabled stages dropped by the last re-parse (banner).
    pub discarded: usize,
    last_synced: Option<String>,
    self_generated: Option<String>,
    pub selected: Option<usize>,
    /// Stage ids shown as JSON although they have a form.
    json_view: HashSet<String>,
    /// Stage id → JSON text being typed that does not parse yet.
    drafts: HashMap<String, String>,
    /// Stage id → form model being edited that does not build a valid body yet.
    form_drafts: HashMap<String, StageForm>,
    preview_seq: u64,
    /// Stage id → document count.
    pub counts: HashMap<String, Count>,
    count_seq: u64,
    /// Collection → indexed leading fields (+ `_id`); `None` while loading.
    indexes: HashMap<String, Option<Vec<String>>>,
    /// Stage id (or `"__source"`) → sampled output, feeding the field suggestions.
    outputs: HashMap<String, Vec<Doc>>,
    /// Field suggestions for the input of stage `fields_at` (the selected card, or the end for a template).
    pub fields: Vec<FieldInfo>,
    fields_at: Option<usize>,
    fields_seq: u64,
    /// Template being answered: (index into TEMPLATES, answers in question order).
    pub tpl: Option<(usize, Vec<String>)>,
    /// "Copy pipeline" feedback until the next change.
    pub copied: bool,
}

/// Chip value text for the form: a JSON string shows without its quotes.
fn value_text(json: &str) -> String {
    match serde_json::from_str::<Value>(json) {
        Ok(Value::String(s)) => s,
        _ => json.to_string(),
    }
}

/// Typed value → JSON text: valid JSON other than a bare word stays, anything else is a string.
fn value_json(text: &str) -> String {
    let t = text.trim();
    match serde_json::from_str::<Value>(t) {
        Ok(v) if !t.is_empty() => v.to_string(),
        _ => Value::from(t).to_string(),
    }
}

fn summary_of(s: &StageEntry, form: Option<&StageForm>, now: i64) -> String {
    if s.name == "$match" {
        if let Some(c) = parse_match(&s.body, now, &off) {
            return summarize_match(&c, &off);
        }
    } else if let Some(f) = form {
        return summarize_stage_form(f);
    }
    // 0.6.0 StageCard: the body, cut at 80 characters.
    let text = s.body.to_string();
    if text.chars().count() > 80 {
        format!("{}…", text.chars().take(79).collect::<String>())
    } else {
        text
    }
}

fn warning_key(k: &str) -> &'static str {
    match k {
        "sort_after_limit" => "builder_warn_sort_after_limit",
        "match_after_reshape" => "builder_warn_match_after_reshape",
        "lookup_unindexed" => "builder_warn_lookup_unindexed",
        "writes_disable_preview" => "builder_warn_writes_disable_preview",
        "zero_docs" => "builder_warn_zero_docs",
        _ => "",
    }
}

fn stage_doc(s: &StageEntry) -> Value {
    let mut m = serde_json::Map::new();
    m.insert(s.name.clone(), s.body.clone());
    Value::Object(m)
}

/// First index where two stage lists differ (`None` = identical).
fn first_change(a: &[StageEntry], b: &[StageEntry]) -> Option<usize> {
    let n = a.len().max(b.len());
    (0..n).find(|&i| a.get(i) != b.get(i))
}

impl Builder {
    pub fn enabled_names(&self) -> Vec<String> {
        self.stages.iter().filter(|s| s.enabled).map(|s| s.name.clone()).collect()
    }

    /// Re-parses `script` unless it is what the builder wrote last or did not change.
    pub fn sync(&mut self, script: &str, now: i64) {
        if self.self_generated.as_deref() == Some(script) || self.last_synced.as_deref() == Some(script) {
            return;
        }
        self.last_synced = Some(script.to_string());
        match parse_pipeline_from_script(script, now) {
            None => self.parse_error = true,
            Some(p) => {
                self.parse_error = false;
                self.discarded = self.stages.iter().filter(|s| !s.enabled).count();
                self.coll = p.coll;
                self.stages = p.stages;
                self.drafts.clear();
                self.form_drafts.clear();
                self.selected = None;
            }
        }
    }

    /// The script for the current stages (remembered so the next sync keeps the cards).
    pub fn regenerate(&mut self) -> String {
        self.copied = false;
        let text = stages_to_script(&self.coll, &self.stages);
        self.self_generated = Some(text.clone());
        self.last_synced = Some(text.clone());
        text
    }

    /// Adds a stage after the selected card (at the end without one) and selects it (0.6.0 `add`).
    pub fn add(&mut self, name: &str) {
        let at = self.selected.map_or(self.stages.len(), |i| (i + 1).min(self.stages.len()));
        self.stages.insert(at, StageEntry { id: new_stage_id(), name: name.into(), body: default_stage_body(name), enabled: true });
        self.selected = Some(at);
    }

    /// The stage operator picker of a card: another operator replaces the body with its default
    /// (0.6.0 `renameStage`). Returns whether the stage changed.
    pub fn rename(&mut self, i: usize, name: &str) -> bool {
        let Some(s) = self.stages.get_mut(i) else { return false };
        if s.name == name || name.is_empty() {
            return false;
        }
        s.name = name.to_string();
        s.body = default_stage_body(name);
        let id = s.id.clone();
        self.drafts.remove(&id);
        self.form_drafts.remove(&id);
        true
    }

    /// "Next?" chips: suggestions after the last enabled stage (0.6.0 `nextSteps`).
    pub fn next_steps(&self) -> Vec<Step> {
        next_steps(self.stages.iter().rev().find(|s| s.enabled).map(|s| (s.name.as_str(), &s.body)))
    }

    /// A "Next?" chip: appends its stage and selects it (0.6.0 `addStep`).
    pub fn add_step(&mut self, k: usize) -> bool {
        let Some(step) = self.next_steps().into_iter().nth(k) else { return false };
        self.stages.push(StageEntry { id: new_stage_id(), name: step.stage.name, body: step.stage.body, enabled: true });
        self.selected = Some(self.stages.len() - 1);
        true
    }

    /// Opens the questions of template `index` ("How many" starts at 10, as 0.6.0).
    pub fn template(&mut self, index: usize) {
        let Some(id) = TEMPLATES.get(index).copied() else { return };
        let answers = template_questions(id).iter().map(|(k, _)| if *k == "n" { "10".to_string() } else { String::new() }).collect();
        self.tpl = Some((index, answers));
    }

    pub fn tpl_edit(&mut self, q: usize, value: &str) {
        if let Some(a) = self.tpl.as_mut().and_then(|(_, a)| a.get_mut(q)) {
            *a = value.to_string();
        }
    }

    /// Every question answered.
    pub fn tpl_ready(&self) -> bool {
        self.tpl.as_ref().is_some_and(|(_, a)| a.iter().all(|v| !v.trim().is_empty()))
    }

    /// Inserts the answered template at the end (0.6.0 `applyTemplate`). Returns whether stages were added.
    pub fn tpl_apply(&mut self) -> bool {
        if !self.tpl_ready() {
            return false;
        }
        let Some((index, answers)) = self.tpl.take() else { return false };
        let id = TEMPLATES[index];
        let args: Vec<(&str, &str)> = template_questions(id).iter().zip(&answers).map(|((k, _), v)| (*k, v.trim())).collect();
        for st in expand_template(id, &args) {
            self.stages.push(StageEntry { id: new_stage_id(), name: st.name, body: st.body, enabled: true });
        }
        true
    }

    /// Card buttons. Returns whether the stages changed.
    pub fn action(&mut self, i: usize, action: &str) -> bool {
        if i >= self.stages.len() {
            return false;
        }
        match action {
            "toggle" => self.stages[i].enabled = !self.stages[i].enabled,
            "up" if i > 0 => self.stages.swap(i, i - 1),
            "down" if i + 1 < self.stages.len() => self.stages.swap(i, i + 1),
            "duplicate" => {
                let mut copy = self.stages[i].clone();
                copy.id = new_stage_id();
                self.stages.insert(i + 1, copy);
            }
            "delete" | "cut" => {
                let gone = self.stages.remove(i);
                self.drafts.remove(&gone.id);
                self.form_drafts.remove(&gone.id);
                self.selected = None;
                if action == "cut" {
                    *lock(&CLIPBOARD) = Some((gone.name, gone.body));
                }
            }
            "copy" => {
                *lock(&CLIPBOARD) = Some((self.stages[i].name.clone(), self.stages[i].body.clone()));
                return false;
            }
            "paste" => {
                let Some((name, body)) = lock(&CLIPBOARD).clone() else { return false };
                self.stages.insert(i + 1, StageEntry { id: new_stage_id(), name, body, enabled: true });
            }
            "form" => {
                let id = self.stages[i].id.clone();
                if !self.json_view.remove(&id) {
                    self.json_view.insert(id);
                }
                return false;
            }
            _ => return false,
        }
        true
    }

    /// JSON typed into a card: applied once it parses. Returns whether the stages changed.
    pub fn body_edited(&mut self, i: usize, text: &str) -> bool {
        let Some(s) = self.stages.get_mut(i) else { return false };
        self.form_drafts.remove(&s.id);
        match serde_json::from_str::<Value>(text) {
            Ok(v) => {
                self.drafts.remove(&s.id);
                if s.body == v {
                    return false;
                }
                s.body = v;
                true
            }
            Err(_) => {
                self.drafts.insert(s.id.clone(), text.to_string());
                false
            }
        }
    }

    /// The single field of a number / text stage form. Returns whether the stages changed.
    pub fn form_edited(&mut self, i: usize, text: &str) -> bool {
        let Some(s) = self.stages.get(i) else { return false };
        let form = match s.name.as_str() {
            "$limit" | "$skip" => text.trim().parse::<f64>().ok().filter(|n| n.fract() == 0.0 && *n >= 0.0).map(StageForm::LimitSkip),
            "$sample" => text.trim().parse::<f64>().ok().filter(|n| n.fract() == 0.0 && *n >= 1.0).map(StageForm::Sample),
            "$count" => Some(text.trim()).filter(|t| !t.is_empty()).map(|t| StageForm::Count(t.to_string())),
            "$sortByCount" => Some(text.trim()).filter(|t| !t.is_empty()).map(|t| StageForm::SortByCount(t.to_string())),
            "$replaceRoot" => Some(text.trim()).filter(|t| !t.is_empty()).map(|t| StageForm::ReplaceRoot(t.to_string())),
            _ => None,
        };
        let Some(form) = form else { return false };
        self.apply_form(i, form)
    }

    /// The form model of stage `i`: a draft being edited, else its parsed body.
    pub fn form_model(&self, i: usize) -> Option<StageForm> {
        let s = self.stages.get(i)?;
        self.form_drafts.get(&s.id).cloned().or_else(|| parse_stage_form(&s.name, &s.body))
    }

    /// Writes a form model: its body when it reads back as a form, else kept as a draft
    /// (0.6.0 StageCard `edit`). Returns whether the stages changed.
    pub fn apply_form(&mut self, i: usize, form: StageForm) -> bool {
        let Some(s) = self.stages.get_mut(i) else { return false };
        let body = build_stage_form(&form);
        if parse_stage_form(&s.name, &body).is_none() {
            self.form_drafts.insert(s.id.clone(), form);
            return false;
        }
        self.form_drafts.remove(&s.id);
        self.drafts.remove(&s.id);
        if s.body == body {
            return false;
        }
        s.body = body;
        true
    }

    /// Structured form edit on stage `i` (see `builder_forms`).
    pub fn struct_edit(&mut self, i: usize, f: impl FnOnce(&mut StageForm) -> bool) -> bool {
        let Some(mut form) = self.form_model(i) else { return false };
        if forms::kind_of(&form).is_empty() || !f(&mut form) {
            return false;
        }
        self.apply_form(i, form)
    }

    /// Chips of `$match` stage `i` (when its form applies).
    pub fn chips(&self, i: usize) -> Option<Vec<Chip>> {
        let s = self.stages.get(i).filter(|s| s.name == "$match")?;
        parse_match(&s.body, now_ms(), &off).filter(|c| c.iter().all(|c| FORM_OPS.contains(&c.op)))
    }

    /// Replaces the chips of `$match` stage `i`.
    pub fn set_chips(&mut self, i: usize, chips: &[Chip]) -> bool {
        let body = build_match(chips, now_ms(), &off);
        match self.stages.get_mut(i) {
            Some(s) if s.body != body => {
                s.body = body;
                true
            }
            _ => false,
        }
    }

    /// Explain advice: the first `$match` after a reshaping stage moves in front of it.
    pub fn move_match_first(&mut self) -> bool {
        const RESHAPING: &[&str] = &["$group", "$project", "$unwind", "$addFields", "$set", "$lookup", "$replaceRoot"];
        let Some(reshape) = self.stages.iter().position(|s| RESHAPING.contains(&s.name.as_str())) else { return false };
        let Some(m) = self.stages.iter().enumerate().position(|(i, s)| i > reshape && s.name == "$match") else { return false };
        let stage = self.stages.remove(m);
        self.stages.insert(reshape, stage);
        true
    }

    /// Enabled stages up to and including `i` (`None` = nothing), `None` overall when it reaches a write stage.
    fn prefix_json(&self, through: Option<usize>) -> Option<(String, usize)> {
        let prefix: Vec<&StageEntry> = match through {
            Some(i) => self.stages.iter().take(i + 1).filter(|s| s.enabled).collect(),
            None => Vec::new(),
        };
        if prefix.iter().any(|s| WRITE_STAGES.contains(&s.name.as_str())) {
            return None;
        }
        Some((Value::Array(prefix.iter().map(|s| stage_doc(s)).collect()).to_string(), prefix.len()))
    }

    /// Enabled stages up to and including `i` as a pipeline, `None` when it reaches a write stage.
    pub fn preview_pipeline(&self, i: usize) -> Option<(String, usize, usize)> {
        let (p, n) = self.prefix_json(Some(i))?;
        Some((p, n, self.stages.iter().filter(|s| s.enabled).count()))
    }

    /// Marks the cards from `from` on as counting and returns the count jobs `(stage id, pipeline)`;
    /// stages at or after a write stage get no count (0.6.0 `runCounts`).
    pub fn begin_counts(&mut self, from: usize) -> (u64, Vec<(String, String)>) {
        self.count_seq += 1;
        let mut jobs = Vec::new();
        let mut blocked = false;
        for i in from..self.stages.len() {
            let id = self.stages[i].id.clone();
            if !self.stages[i].enabled || blocked {
                self.counts.remove(&id);
                continue;
            }
            match self.prefix_json(Some(i)) {
                Some((p, _)) => {
                    self.counts.insert(id.clone(), Count::Counting);
                    jobs.push((id, p));
                }
                None => {
                    blocked = true;
                    self.counts.remove(&id);
                }
            }
        }
        self.counts.retain(|k, _| self.stages.iter().any(|s| &s.id == k));
        (self.count_seq, jobs)
    }

    /// Collections whose index list the warnings need and that are not loaded / loading yet.
    pub fn missing_indexes(&mut self) -> Vec<String> {
        let mut wanted = vec![self.coll.clone()];
        for s in self.stages.iter().filter(|s| s.name == "$lookup") {
            if let Some(from) = s.body.get("from").and_then(Value::as_str) {
                wanted.push(from.to_string());
            }
        }
        let mut out = Vec::new();
        for c in wanted {
            if !c.is_empty() && !self.indexes.contains_key(&c) {
                self.indexes.insert(c.clone(), None);
                out.push(c);
            }
        }
        out
    }

    /// Index list of `coll` (raw `listIndexes` documents) arrived.
    pub fn set_indexes(&mut self, coll: &str, raw: &[String]) {
        let mut fields: Vec<String> = indexed_leading_fields(raw).into_iter().collect();
        fields.push("_id".into());
        self.indexes.insert(coll.to_string(), Some(fields));
    }

    /// Drops the sampled outputs of stages from `from` on (their input changed).
    fn invalidate_from(&mut self, from: usize) {
        for s in self.stages.iter().skip(from) {
            self.outputs.remove(&s.id);
        }
        if from == 0 {
            self.outputs.remove("__source");
        }
        if self.fields_at.is_some_and(|a| a >= from) {
            self.fields_at = None;
        }
    }

    /// Cache key of the documents flowing into stage `at`.
    fn input_key(&self, at: usize) -> String {
        if at == 0 {
            "__source".into()
        } else {
            self.stages.get(at - 1).map_or_else(|| "__source".into(), |s| s.id.clone())
        }
    }

    /// Field suggestions from sampled documents entering stage `at` (indexed flags only for the source).
    pub fn set_fields(&mut self, at: usize, docs: &[Doc]) {
        let indexed: HashSet<String> = if at == 0 { self.indexes.get(&self.coll).cloned().flatten().unwrap_or_default().into_iter().collect() } else { HashSet::new() };
        let schema = infer_schema(docs);
        self.fields = field_infos(&merge_columns(Some(&schema), docs), &indexed);
        self.fields_at = Some(at);
    }

    pub fn rows(&self, now: i64) -> Vec<StageRow> {
        let mut warnings = stage_warnings(&self.stages, &|c| self.indexes.get(c).cloned().flatten());
        for (index, s) in self.stages.iter().enumerate() {
            if self.counts.get(&s.id) == Some(&Count::Docs(0)) {
                warnings.push(lumio_domain::stage_forms::StageWarning { index, key: "zero_docs" });
            }
        }
        self.stages
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let model = if s.name == "$match" { None } else { self.form_model(i) };
                let (form, form_text) = match (&model, s.name.as_str()) {
                    (_, "$match") => match self.chips(i) {
                        Some(_) => ("match", String::new()),
                        None => ("", String::new()),
                    },
                    (Some(StageForm::LimitSkip(n)) | Some(StageForm::Sample(n)), _) => ("number", format!("{n}")),
                    (Some(StageForm::Count(t)) | Some(StageForm::SortByCount(t)) | Some(StageForm::ReplaceRoot(t)), _) => ("text", t.clone()),
                    (Some(f), _) => (forms::kind_of(f), String::new()),
                    (None, _) => ("", String::new()),
                };
                let draft = self.drafts.get(&s.id);
                let body = draft.cloned().unwrap_or_else(|| serde_json::to_string_pretty(&s.body).unwrap_or_default());
                let warning = warnings.iter().find(|w| w.index == i).map(|w| warning_key(w.key)).filter(|k| !k.is_empty());
                let count = match self.counts.get(&s.id) {
                    Some(Count::Counting) => msg("builder_counting", &[]),
                    Some(Count::Docs(1)) => msg("builder_docs_one", &["1"]),
                    Some(Count::Docs(n)) => msg("builder_docs", &[&n.to_string()]),
                    Some(Count::Error) => crate::msg::raw("—"),
                    None => Default::default(),
                };
                StageRow {
                    pick: stage_options().iter().position(|o| o.0.is_empty() && o.1 == s.name).map_or(-1, |p| p as i32),
                    name: s.name.as_str().into(),
                    enabled: s.enabled,
                    summary: summary_of(s, model.as_ref(), now).into(),
                    body: body.into(),
                    invalid: draft.is_some(),
                    form: form.into(),
                    form_text: form_text.into(),
                    show_form: !form.is_empty() && !self.json_view.contains(&s.id),
                    count,
                    count_error: self.counts.get(&s.id) == Some(&Count::Error),
                    advanced: form.is_empty(),
                    warning: warning.map(|k| msg(k, &[])).unwrap_or_default(),
                }
            })
            .collect()
    }
}

/// Every stage operator of the picker, grouped as in 0.6.0.
#[cfg(test)]
pub fn stage_names() -> Vec<&'static str> {
    STAGE_CATEGORIES.iter().flat_map(|(_, names)| names.iter().copied()).collect()
}

/// The grouped picker rows (0.6.0 StagePicker): `(category, "", "")` heads its group, then
/// `("", name, detail)` per stage (detail from `mongo_ops::PIPELINE_STAGES`).
pub fn stage_options() -> Vec<(&'static str, &'static str, &'static str)> {
    let detail = |n: &str| lumio_domain::mongo_ops::PIPELINE_STAGES.iter().find(|e| e.label == n).and_then(|e| e.detail).unwrap_or("");
    STAGE_CATEGORIES
        .iter()
        .flat_map(|(cat, names)| std::iter::once((*cat, "", "")).chain(names.iter().map(move |n| ("", *n, detail(n)))))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCRIPT: &str = "db.getCollection(\"orders\").aggregate([\n  { \"$match\": { \"status\": \"shipped\" } },\n  { \"$group\": { \"_id\": \"$c\" } },\n  { \"$limit\": 5 }\n])";

    // pipelineTree.test.ts (sync / regenerate / edits)
    #[test]
    fn script_and_cards_stay_in_sync() {
        let mut b = Builder::default();
        b.sync(SCRIPT, 0);
        assert!(!b.parse_error);
        assert_eq!(b.coll, "orders");
        assert_eq!(b.enabled_names(), ["$match", "$group", "$limit"]);
        let ids: Vec<String> = b.stages.iter().map(|s| s.id.clone()).collect();
        // The script the builder wrote does not re-parse (card ids survive).
        assert!(b.action(2, "toggle"));
        let text = b.regenerate();
        assert!(!text.contains("$limit"), "a disabled stage leaves the script: {text}");
        b.sync(&text, 0);
        assert_eq!(b.stages.iter().map(|s| s.id.clone()).collect::<Vec<_>>(), ids);
        // A hand-edited script re-parses and reports the dropped disabled stage.
        b.sync("db.getCollection(\"orders\").aggregate([{ \"$count\": \"n\" }])", 0);
        assert_eq!((b.stages.len(), b.discarded), (1, 1));
        b.sync("db.orders.find({})", 0);
        assert!(b.parse_error, "not an aggregate");
    }

    #[test]
    fn card_actions_forms_and_json() {
        let mut b = Builder::default();
        b.sync(SCRIPT, 0);
        assert!(b.action(0, "down"));
        assert_eq!(b.stages[1].name, "$match");
        assert!(b.move_match_first());
        assert_eq!(b.stages[0].name, "$match");
        assert!(b.action(2, "duplicate"));
        assert_eq!(b.enabled_names(), ["$match", "$group", "$limit", "$limit"]);
        assert!(b.action(3, "delete"));
        // $limit form: a whole number ≥ 0.
        let rows = b.rows(0);
        assert_eq!((rows[2].form.as_str(), rows[2].form_text.as_str(), rows[2].show_form), ("number", "5", true));
        assert!(b.form_edited(2, "20"));
        assert_eq!(b.stages[2].body, serde_json::json!(20));
        assert!(!b.form_edited(2, "x"), "not a number: unchanged");
        assert!(!b.form_edited(2, "1.5"), "not a whole number: unchanged");
        // $group: a structured form.
        assert_eq!(b.rows(0)[1].form, "group");
        assert!(!b.rows(0)[1].advanced);
        // JSON editing: applied once valid; the draft is kept meanwhile.
        assert!(!b.body_edited(1, "{ \"_id\": "));
        assert!(b.rows(0)[1].invalid);
        assert!(b.body_edited(1, "{ \"_id\": \"$d\" }"));
        assert!(!b.rows(0)[1].invalid);
        assert!(b.body_edited(1, "{ \"_id\": \"$d\", \"x\": { \"$top\": 1 } }"));
        assert!(b.rows(0)[1].advanced, "no form for $top: JSON only");
        // $match form: chips.
        assert_eq!(b.rows(0)[0].form, "match");
        let mut chips = b.chips(0).unwrap();
        chips.push(Chip::new("total", ChipOp::Gt, vec!["100".into()]));
        assert!(b.set_chips(0, &chips));
        assert_eq!(b.stages[0].body, serde_json::json!({ "status": "shipped", "total": { "$gt": 100 } }));
        assert_eq!(b.rows(0)[0].summary, "status = shipped, total > 100");
        // Form ↔ JSON toggle is view state only.
        assert!(!b.action(0, "form"));
        assert!(!b.rows(0)[0].show_form);
    }

    // StageCard.svelte `edit`: a form model that does not build a valid body stays a draft.
    #[test]
    fn structured_form_drafts_until_the_body_is_valid() {
        let mut b = Builder::default();
        b.sync("db.getCollection(\"o\").aggregate([{ \"$group\": { \"_id\": \"$a\", \"n\": { \"$sum\": 1 } } }])", 0);
        assert!(!b.struct_edit(0, |f| forms::add(f, "by")), "empty by field: draft only");
        assert_eq!(b.stages[0].body, serde_json::json!({ "_id": "$a", "n": { "$sum": 1 } }));
        assert_eq!(forms::rows(&b.form_model(0).unwrap()).1.len(), 3, "the draft shows its empty row");
        assert!(b.struct_edit(0, |f| forms::edit(f, 1, "a", "b")));
        assert_eq!(b.stages[0].body["_id"], serde_json::json!({ "a": "$a", "b": "$b" }));
        assert_eq!(b.rows(0)[0].summary, "by a, b · count");
    }

    // pipelineTree.test.ts "stage clipboard (cut/copy/paste/duplicate)"
    // pipelineTree.test.ts (renameStage / nextSteps / addStep) + StageCard's operator picker.
    #[test]
    fn operator_picker_and_next_step_chips() {
        let mut b = Builder::default();
        b.sync(SCRIPT, 0);
        assert_eq!(b.rows(0)[2].pick, stage_options().iter().position(|o| o.1 == "$limit").unwrap() as i32);
        // Another operator: the body becomes its default; the same operator changes nothing.
        assert!(!b.rename(2, "$limit"));
        assert!(b.rename(2, "$skip"));
        assert_eq!((b.stages[2].name.as_str(), &b.stages[2].body), ("$skip", &serde_json::json!(10)));
        assert!(!b.rename(9, "$skip"));
        // "Next?" follows the last enabled stage.
        let labels = |b: &Builder| b.next_steps().into_iter().map(|s| s.label).collect::<Vec<_>>();
        assert_eq!(labels(&b), ["Limit 10"]);
        assert!(b.action(2, "toggle"));
        assert_eq!(labels(&b), ["Sort by _id ↓", "Limit 10"], "the disabled $skip is skipped");
        assert!(b.add_step(1));
        assert_eq!((b.stages.len(), b.stages[3].name.as_str(), b.selected), (4, "$limit", Some(3)));
        assert!(labels(&b).is_empty(), "nothing after $limit");
        assert!(!b.add_step(0));
        assert_eq!(labels(&Builder::default()), ["Filter ($match)", "Group ($group)"]);
    }

    #[test]
    fn stage_clipboard_is_shared_between_builders() {
        *lock(&CLIPBOARD) = None;
        let mut a = Builder::default();
        a.sync(SCRIPT, 0);
        assert!(!a.action(0, "paste"), "pasting with an empty clipboard does nothing");
        assert!(!a.action(0, "copy"), "copy keeps the stages");
        assert_eq!(a.stages.len(), 3);
        let mut b = Builder::default();
        b.sync("db.getCollection(\"x\").aggregate([{ \"$limit\": 1 }])", 0);
        assert!(b.action(0, "paste"));
        assert_eq!(b.enabled_names(), ["$limit", "$match"]);
        assert_ne!(b.stages[1].id, a.stages[0].id, "a pasted stage gets a fresh id");
        assert!(a.action(1, "cut"));
        assert_eq!(a.enabled_names(), ["$match", "$limit"]);
        assert!(a.action(1, "paste"));
        assert_eq!(a.enabled_names(), ["$match", "$limit", "$group"]);
        *lock(&CLIPBOARD) = None;
    }

    #[test]
    fn preview_counts_warnings_and_templates() {
        let mut b = Builder::default();
        b.sync(SCRIPT, 0);
        let (p, stage, of) = b.preview_pipeline(1).unwrap();
        assert_eq!((stage, of), (2, 3));
        assert!(p.starts_with("[{\"$match\""));
        // Counts: every enabled card from the change on, none from a write stage on.
        b.selected = Some(2);
        b.add("$out");
        assert_eq!(b.selected, Some(3), "added after the selected card and selected");
        assert_eq!(b.preview_pipeline(3), None);
        assert_eq!(b.stages[3].body, serde_json::json!("REPLACE_WITH_COLLECTION_NAME"));
        let (_, jobs) = b.begin_counts(1);
        assert_eq!(jobs.len(), 2, "$group and $limit, not $out");
        assert!(jobs[1].1.ends_with("{\"$limit\":5}]"));
        assert_eq!(b.rows(0)[1].count.key, "builder_counting");
        b.counts.insert(b.stages[1].id.clone(), Count::Docs(0));
        b.counts.insert(b.stages[2].id.clone(), Count::Docs(1));
        let rows = b.rows(0);
        assert_eq!(rows[1].warning.key, "builder_warn_zero_docs");
        assert_eq!((rows[2].count.key.as_str(), rows[2].count.arg.as_str()), ("builder_docs_one", "1"));
        assert_eq!(rows[3].warning.key, "builder_warn_writes_disable_preview");
        // Index-based warning: the joined field has no index in the other collection.
        b.sync("db.getCollection(\"o\").aggregate([{ \"$lookup\": { \"from\": \"users\", \"localField\": \"u\", \"foreignField\": \"email\", \"as\": \"x\" } }])", 0);
        assert_eq!(b.missing_indexes(), ["o", "users"]);
        assert!(b.missing_indexes().is_empty(), "requested once");
        assert_eq!(b.rows(0)[0].warning.key, "", "unknown while loading");
        b.set_indexes("users", &[r#"{"v":2,"key":{"_id":1},"name":"_id_"}"#.to_string()]);
        assert_eq!(b.rows(0)[0].warning.key, "builder_warn_lookup_unindexed");
        b.set_indexes("users", &[r#"{"key":{"email":1},"name":"email_1"}"#.to_string()]);
        assert_eq!(b.rows(0)[0].warning.key, "");
        // Templates ask first (TemplatePicker), then insert at the end.
        b.template(1);
        assert_eq!(b.tpl, Some((1, vec![String::new(), "10".into()])));
        assert!(!b.tpl_ready());
        assert!(!b.tpl_apply());
        b.tpl_edit(0, "city");
        assert!(b.tpl_ready());
        assert!(b.tpl_apply());
        assert_eq!(b.enabled_names(), ["$lookup", "$group", "$sort", "$limit"]);
        assert_eq!(b.stages[1].body, serde_json::json!({ "_id": "$city", "count": { "$sum": 1 } }));
        assert_eq!(b.stages[3].body, serde_json::json!(10));
        assert_eq!(b.tpl, None);
        assert!(stage_names().contains(&"$lookup"));
        assert_eq!(value_json("shipped"), "\"shipped\"");
        assert_eq!(value_json("100"), "100");
        assert_eq!(value_text("\"a\""), "a");
    }

    // StagePicker.svelte: `<optgroup>` per category, options "name — detail".
    #[test]
    fn stage_options_group_like_the_0_6_0_picker() {
        let o = stage_options();
        assert_eq!(o[0], ("filter", "", ""));
        assert_eq!(o[1], ("", "$match", "filter documents"));
        let heads: Vec<&str> = o.iter().filter(|r| !r.0.is_empty()).map(|r| r.0).collect();
        assert_eq!(heads, ["filter", "reshape", "group", "join", "output"]);
        let names: Vec<&str> = o.iter().filter(|r| r.0.is_empty()).map(|r| r.1).collect();
        assert_eq!(names, stage_names());
        assert!(o.iter().filter(|r| r.0.is_empty()).all(|r| !r.2.is_empty()), "every stage has its detail");
    }

    #[test]
    fn field_suggestions_come_from_the_previous_stage_output() {
        let mut b = Builder::default();
        b.sync(SCRIPT, 0);
        assert_eq!(b.input_key(0), "__source");
        assert_eq!(b.input_key(2), b.stages[1].id);
        b.indexes.insert("orders".into(), Some(vec!["status".into(), "_id".into()]));
        let docs: Vec<Doc> = vec![serde_json::from_str(r#"{"_id":1,"status":"a","n":{"$numberInt":"2"}}"#).unwrap(), serde_json::from_str(r#"{"_id":2,"status":"b"}"#).unwrap()];
        b.set_fields(0, &docs);
        let st = b.fields.iter().find(|f| f.path == "status").unwrap();
        assert!(st.indexed);
        let n = b.fields.iter().find(|f| f.path == "n").unwrap();
        assert_eq!((n.ty.as_str(), n.presence), ("number", Some(0.5)));
        b.set_fields(1, &docs);
        assert!(!b.fields.iter().any(|f| f.indexed), "indexes only describe the collection itself");
        b.outputs.insert(b.stages[1].id.clone(), docs);
        b.invalidate_from(1);
        assert!(b.outputs.is_empty() && b.fields_at.is_none());
    }
}
