//! State of one DocPeek drawer (0.6.0 `docPeek.svelte.ts` + `DocPeekDrawer.svelte` view state): the
//! shown document, edit draft with its change list, the "unsaved changes" question, the reference
//! trail (documents reached by following an ObjectId) and what the Fields view has expanded.
//!
//! Pure state transitions; the host (a collection tab, a query tab) does the I/O: it fetches the full
//! document after [`PeekState::begin_load`], writes after [`PeekState::save_request`], and acts on
//! what [`PeekState::continue_pending`] / [`PeekState::sync`] return. Drawer width / pin are app-wide
//! prefs (`peek-width`, `peek-pinned`, 0.6.0 settings keys).
//!
//! Edit mode edits the document as Extended JSON text (0.6.0 used its tree editor here).

use std::collections::HashSet;

use lumio_domain::cell_preview::preview_cell_local;
use lumio_domain::doc::Doc;
use lumio_domain::doc_diff::{diff_docs, format_change, DocChange};
use lumio_domain::docid::id_json;
use lumio_domain::docparse::parse_document_text;
use lumio_domain::extjson::{describe_value, truncate_for_display};
use lumio_domain::ref_target::followable_value;
use lumio_domain::tree_flatten::{field_path, flatten_docs, RowValue};
use serde_json::Value;
use slint::{ModelRc, VecModel};

use crate::msg::msg;
use crate::{Msg, PeekData, PeekField};

pub const WIDTH_KEY: &str = "peek-width";
pub const PINNED_KEY: &str = "peek-pinned";
pub const MIN_W: f32 = 280.0;
pub const DEFAULT_W: f32 = 360.0;
/// Documents remembered behind the current one while following references.
pub const BACK_LIMIT: usize = 20;
/// Longest JSON shown on screen (the copy is complete).
const SHOWN_MAX: usize = 200_000;

/// 0.6.0 `readPosInt(PEEK_WIDTH_KEY, 360)` clamped to the minimum.
pub fn read_width(v: Option<&str>) -> f32 {
    let n = v.and_then(|s| s.trim().parse::<f64>().ok()).filter(|n| n.is_finite() && *n >= 1.0).map_or(DEFAULT_W, |n| n.floor() as f32);
    n.max(MIN_W)
}

pub fn read_pinned(v: Option<&str>) -> bool {
    v == Some("true")
}

/// Where a shown document lives (`coll` empty: results with no single source).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Source {
    pub db: String,
    pub coll: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Confirm {
    #[default]
    None,
    Close,
    Switch,
}

#[derive(Debug, Clone)]
struct Frame {
    /// `None`: the drawer was closed when the reference was followed — Back closes it again.
    doc: Option<Doc>,
    source: Option<Source>,
    last_row: Option<Doc>,
    target_id: Option<String>,
    ref_mode: bool,
    via: String,
}

/// What the host does after the pending question was answered (or after [`PeekState::sync`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    Nothing,
    /// Load this host row (fetch its full copy, then [`PeekState::finish_load`]).
    Load(Doc),
}

#[derive(Debug, Clone, Default)]
pub struct PeekState {
    pub open: bool,
    pub edit: bool,
    pub doc: Option<Doc>,
    pub draft_text: String,
    pub draft: Option<Doc>,
    pub draft_error: Msg,
    pub loading: bool,
    pub error: Msg,
    pub saving: bool,
    pub stale: bool,
    pub confirm: Confirm,
    pub source: Option<Source>,
    last_row: Option<Doc>,
    last_edit: bool,
    target_id: Option<String>,
    pending_target: Option<Doc>,
    pending_ref: Option<(Doc, Source, String)>,
    pub seq: u64,
    back: Vec<Frame>,
    pub ref_mode: bool,
    /// 0 Fields, 1 JSON.
    pub tab: u8,
    open_paths: HashSet<String>,
    pub diff_open: bool,
    /// The host's session refuses writes: no Edit / Delete (0.6.0 DocPeek `canEdit`).
    pub read_only: bool,
    /// The JSON tab's text of `doc` (cut for display), formatted once per document by [`Self::set_doc`].
    shown_json: slint::SharedString,
}

fn id_tail(d: Option<&Doc>) -> Option<String> {
    let d = d?;
    match d.get("_id")? {
        Value::Object(o) if o.get("$oid").is_some_and(Value::is_string) => {
            let s = o["$oid"].as_str().unwrap_or_default();
            Some(s.chars().skip(s.chars().count().saturating_sub(4)).collect())
        }
        v => Some(v.to_string().chars().take(12).collect()),
    }
}

impl PeekState {
    /// Unsaved edits: the draft differs from the document.
    pub fn changes(&self) -> Vec<DocChange> {
        match (self.edit, &self.doc, &self.draft) {
            (true, Some(d), Some(n)) => diff_docs(d, n),
            _ => Vec::new(),
        }
    }

    pub fn dirty(&self) -> bool {
        self.edit && (self.draft.is_none() || !self.changes().is_empty())
    }

    /// The document can be saved back (has an `_id` and a source collection, on a writable session).
    pub fn can_edit(&self) -> bool {
        !self.read_only && self.doc.as_ref().is_some_and(|d| id_json(d).is_some()) && self.source.as_ref().is_some_and(|s| !s.coll.is_empty())
    }

    /// Starts showing host row `row` (from `source`); the host fetches the full copy and calls
    /// [`Self::finish_load`] with the returned sequence number.
    pub fn begin_load(&mut self, row: Doc, source: Source, edit: bool) -> u64 {
        self.seq += 1;
        self.open = true;
        self.loading = true;
        self.error = Msg::default();
        self.stale = false;
        self.confirm = Confirm::None;
        self.edit = false;
        self.draft = None;
        self.target_id = id_json(&row);
        self.last_row = Some(row);
        self.last_edit = edit;
        self.source = Some(source);
        self.back.clear();
        self.ref_mode = false;
        self.seq
    }

    /// The full copy arrived (or failed). Stale loads (another started since) are ignored.
    pub fn finish_load(&mut self, seq: u64, res: Result<Doc, Msg>) {
        if seq != self.seq {
            return;
        }
        self.loading = false;
        match res {
            Ok(d) => {
                self.set_doc(Some(d));
                self.open_paths.clear();
                if self.last_edit {
                    self.start_edit();
                }
            }
            Err(e) => {
                self.set_doc(None);
                self.error = e;
            }
        }
    }

    /// Re-runs the last load (after a failure).
    pub fn retry(&mut self) -> Option<(Doc, Source, bool)> {
        Some((self.last_row.clone()?, self.source.clone()?, self.last_edit))
    }

    /// Shows a document reached by following a reference (already fetched from `src`). The current
    /// one goes on the back stack; with unsaved edits it asks first (returns false).
    pub fn show_ref(&mut self, doc: Doc, src: Source, via: &str) -> bool {
        if self.dirty() {
            self.pending_ref = Some((doc, src, via.to_string()));
            self.confirm = Confirm::Switch;
            return false;
        }
        let origin = if self.open && self.loading && self.last_row.is_some() {
            Frame { doc: self.last_row.clone(), source: self.source.clone(), last_row: self.last_row.clone(), target_id: self.target_id.clone(), ref_mode: self.ref_mode, via: via.into() }
        } else if self.open && self.doc.is_some() {
            Frame { doc: self.doc.clone(), source: self.source.clone(), last_row: self.last_row.clone(), target_id: self.target_id.clone(), ref_mode: self.ref_mode, via: via.into() }
        } else {
            Frame { doc: None, source: None, last_row: None, target_id: None, ref_mode: false, via: via.into() }
        };
        self.back.push(origin);
        let extra = self.back.len().saturating_sub(BACK_LIMIT);
        self.back.drain(..extra);
        self.seq += 1; // an in-flight host load must not overwrite the referenced document
        self.open = true;
        self.loading = false;
        self.error = Msg::default();
        self.stale = false;
        self.confirm = Confirm::None;
        self.edit = false;
        self.draft = None;
        self.target_id = id_json(&doc);
        self.last_row = Some(doc.clone());
        self.set_doc(Some(doc));
        self.source = Some(src);
        self.ref_mode = true;
        self.open_paths.clear();
        true
    }

    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    /// Back to the document the current one was reached from.
    pub fn back(&mut self) -> bool {
        if self.dirty() {
            return false;
        }
        let Some(prev) = self.back.last().cloned() else { return false };
        if prev.doc.is_none() {
            self.reset();
            return true;
        }
        self.back.pop();
        self.seq += 1;
        self.edit = false;
        self.draft = None;
        self.error = Msg::default();
        self.stale = false;
        self.confirm = Confirm::None;
        self.set_doc(prev.doc);
        self.source = prev.source;
        self.last_row = prev.last_row;
        self.target_id = prev.target_id;
        self.ref_mode = prev.ref_mode;
        self.open_paths.clear();
        true
    }

    /// Reference trail: `orders › user → users / …a1f3` (empty unless a reference was followed).
    pub fn crumbs(&self) -> String {
        if self.back.is_empty() {
            return String::new();
        }
        let mut parts: Vec<String> = self
            .back
            .iter()
            .map(|f| {
                let coll = f.source.as_ref().map(|s| s.coll.clone()).unwrap_or_default();
                if f.via.is_empty() {
                    coll
                } else {
                    format!("{coll} › {}", f.via)
                }
            })
            .collect();
        let coll = self.source.as_ref().map(|s| s.coll.clone()).unwrap_or_default();
        parts.push(match id_tail(self.doc.as_ref()) {
            Some(t) => format!("{coll} / …{t}"),
            None => coll,
        });
        parts.join(" → ")
    }

    /// Re-targets the drawer at host row `row`: `None` when it already shows it or must ask first
    /// (unsaved edits: the question is raised), else the row to load.
    pub fn follow(&mut self, row: Doc) -> Option<Doc> {
        let id = id_json(&row);
        if id.is_some() && id == self.target_id && !self.ref_mode {
            return None;
        }
        if self.dirty() {
            self.pending_target = Some(row);
            self.confirm = Confirm::Switch;
            return None;
        }
        Some(row)
    }

    pub fn reset(&mut self) {
        let (tab, seq) = (self.tab, self.seq + 1);
        *self = PeekState { tab, seq, ..PeekState::default() };
    }

    /// Closes, or asks Save / Discard / Stay when there are unsaved edits (returns false).
    pub fn request_close(&mut self) -> bool {
        if self.dirty() {
            self.confirm = Confirm::Close;
            return false;
        }
        self.reset();
        true
    }

    /// Carries out what the question was about (after Save or Discard).
    pub fn continue_pending(&mut self) -> Next {
        let kind = std::mem::take(&mut self.confirm);
        let target = self.pending_target.take();
        let pending_ref = self.pending_ref.take();
        match (kind, target, pending_ref) {
            (Confirm::Switch, _, Some((doc, src, via))) => {
                self.show_ref(doc, src, &via);
                Next::Nothing
            }
            (Confirm::Switch, Some(t), None) => Next::Load(t),
            (Confirm::Close, _, _) => {
                self.reset();
                Next::Nothing
            }
            _ => Next::Nothing,
        }
    }

    pub fn confirm_stay(&mut self) {
        self.confirm = Confirm::None;
        self.pending_target = None;
        self.pending_ref = None;
    }

    pub fn start_edit(&mut self) {
        let Some(doc) = self.doc.clone().filter(|_| self.can_edit()) else { return };
        self.draft_text = serde_json::to_string_pretty(&doc).unwrap_or_default();
        self.draft = Some(doc);
        self.draft_error = Msg::default();
        self.edit = true;
        self.diff_open = false;
    }

    /// The draft text was edited: parsed at once (an invalid text keeps the last parse out).
    pub fn set_draft_text(&mut self, text: &str) {
        self.draft_text = text.to_string();
        match parse_document_text(text) {
            Ok(d) => {
                self.draft = Some(d);
                self.draft_error = Msg::default();
            }
            Err(e) => {
                self.draft = None;
                self.draft_error = msg(e.error, &[e.detail.as_deref().unwrap_or_default()]);
            }
        }
    }

    pub fn discard(&mut self) {
        self.draft = None;
        self.edit = false;
        self.error = Msg::default();
        self.draft_error = Msg::default();
    }

    /// Save can run: a parsed draft with changes.
    pub fn can_save(&self) -> bool {
        self.edit && self.draft.is_some() && !self.changes().is_empty()
    }

    /// Starts a save: `(id, source, before, after)`, `None` when nothing can be saved.
    pub fn save_request(&mut self) -> Option<(String, Source, Doc, Doc)> {
        if self.saving || !self.can_save() {
            return None;
        }
        let doc = self.doc.clone()?;
        let id = id_json(&doc)?;
        let src = self.source.clone().filter(|s| !s.coll.is_empty())?;
        self.saving = true;
        self.error = Msg::default();
        Some((id, src, doc, self.draft.clone()?))
    }

    /// The save finished: on success the saved document is shown in view mode.
    pub fn save_done(&mut self, saved: Result<Doc, Msg>) -> bool {
        self.saving = false;
        match saved {
            Ok(d) => {
                self.last_row = Some(d.clone());
                self.set_doc(Some(d));
                self.draft = None;
                self.edit = false;
                self.stale = false;
                true
            }
            Err(e) => {
                self.error = e;
                false
            }
        }
    }

    /// `_id` (canonical ExtJSON) of the host row a [`Self::sync_row`] needs; `None`: nothing to sync.
    pub fn sync_target(&self) -> Option<String> {
        if !self.open || self.ref_mode {
            return None;
        }
        self.target_id.clone()
    }

    /// The host's rows changed (reload, page change, edit); `row` is the one with
    /// [`Self::sync_target`]'s `_id`, if still loaded. A vanished document closes a clean drawer and
    /// is flagged stale on a dirty one; a changed row is reloaded when clean and flagged when dirty.
    /// Returns the row to reload.
    pub fn sync_row(&mut self, row: Option<Doc>) -> Option<Doc> {
        self.sync_target()?;
        let Some(row) = row else {
            if self.dirty() {
                self.stale = true;
            } else {
                self.reset();
            }
            return None;
        };
        if Some(&row) == self.last_row.as_ref() {
            return None;
        }
        if self.dirty() {
            self.stale = true;
            return None;
        }
        Some(row)
    }

    /// An undo wrote to `(db, coll)`: a clean drawer showing it reloads (returns the row), a dirty
    /// or referenced one is flagged stale.
    pub fn refresh_if_showing(&mut self, db: &str, coll: &str) -> Option<(Doc, Source)> {
        let src = self.source.clone()?;
        if !self.open || src.db != db || src.coll != coll {
            return None;
        }
        if self.dirty() || self.ref_mode {
            self.stale = true;
            return None;
        }
        Some((self.last_row.clone()?, src))
    }

    /// Expands / collapses Fields row `index`.
    pub fn toggle(&mut self, index: usize) {
        let Some(doc) = self.doc.as_ref() else { return };
        let docs = std::slice::from_ref(doc);
        let mut open = self.open_paths.clone();
        open.insert("#0".into());
        let rows = flatten_docs(docs, &open);
        let Some(r) = rows.iter().filter(|r| r.depth > 0).nth(index) else { return };
        if !r.expandable {
            return;
        }
        let p = r.path.clone();
        if !self.open_paths.remove(&p) {
            self.open_paths.insert(p);
        }
    }

    /// Path (relative to the document) and value of Fields row `index`.
    pub fn field_at(&self, index: usize) -> Option<(String, Value)> {
        let doc = self.doc.as_ref()?;
        let mut open = self.open_paths.clone();
        open.insert("#0".into());
        let rows = flatten_docs(std::slice::from_ref(doc), &open);
        let r = rows.into_iter().filter(|r| r.depth > 0).nth(index)?;
        match r.value {
            RowValue::Field(v) => Some((field_path(&r.path).to_string(), v.clone())),
            RowValue::Doc(_) => None,
        }
    }

    fn fields(&self) -> Vec<PeekField> {
        let Some(doc) = self.doc.as_ref() else { return Vec::new() };
        let mut open = self.open_paths.clone();
        open.insert("#0".into());
        let off = &crate::local_time::utc_offset_minutes;
        let mut out = Vec::new();
        // `_id` first (0.6.0 shows it through the header id; flattenDocs leaves it out).
        let rows = flatten_docs(std::slice::from_ref(doc), &open);
        for r in rows.iter().filter(|r| r.depth > 0) {
            let RowValue::Field(v) = r.value else { continue };
            let ty = describe_value(v).ty.as_str();
            let path = field_path(&r.path);
            let value = if r.expandable || r.child_count.is_some() {
                let n = r.child_count.unwrap_or(0);
                if ty == "array" { format!("[ {n} ]") } else { format!("{{ {n} }}") }
            } else {
                match v {
                    Value::String(s) => truncate_for_display(&Value::String(s.chars().take(20_000).collect()).to_string(), 2_000),
                    _ => preview_cell_local(Some(v), 200, off).text,
                }
            };
            out.push(PeekField {
                key: r.key.clone().into(),
                value: value.into(),
                ty: ty.into(),
                depth: (r.depth as i32) - 1,
                expandable: r.expandable,
                open: self.open_paths.contains(&r.path),
                followable: ty != "array" && followable_value(path, Some(v)).is_some(),
            });
        }
        out
    }

    fn set_doc(&mut self, doc: Option<Doc>) {
        self.shown_json = doc.as_ref().map(|d| truncate_for_display(&serde_json::to_string_pretty(d).unwrap_or_default(), SHOWN_MAX).into()).unwrap_or_default();
        self.doc = doc;
    }

    /// Full JSON text of the shown document (copy); empty when none.
    pub fn json(&self) -> String {
        self.doc.as_ref().map(|d| serde_json::to_string_pretty(d).unwrap_or_default()).unwrap_or_default()
    }

    /// Short `_id` of the header (`64b0…01a` style for long ids).
    pub fn short_id(&self) -> String {
        let Some(doc) = self.doc.as_ref() else { return String::new() };
        let Some(id) = id_json(doc) else { return String::new() };
        let text = doc.get("_id").and_then(|v| v.get("$oid")).and_then(Value::as_str).map(str::to_string).unwrap_or(id);
        let n = text.chars().count();
        if n > 14 {
            let head: String = text.chars().take(8).collect();
            let tail: String = text.chars().skip(n - 3).collect();
            format!("{head}…{tail}")
        } else {
            text
        }
    }

    /// The drawer's model. `selection`: rows selected in the host; `can_duplicate`: the host can
    /// insert a copy (query results with no single source cannot).
    pub fn data(&self, pinned: bool, width: f32, selection: usize, can_duplicate: bool) -> PeekData {
        let changes: Vec<slint::SharedString> = self.changes().iter().map(|c| format_change(c).into()).collect();
        PeekData {
            open: self.open,
            pinned,
            width: width.max(MIN_W),
            short_id: self.short_id().into(),
            is_ref: self.ref_mode,
            ref_coll: self.source.as_ref().map(|s| s.coll.clone()).unwrap_or_default().into(),
            crumbs: self.crumbs().into(),
            can_back: self.can_back(),
            selection: selection.min(i32::MAX as usize) as i32,
            edit: self.edit,
            tab: i32::from(self.tab),
            fields: ModelRc::new(VecModel::from(self.fields())),
            text: self.shown_json.clone(),
            changes: ModelRc::new(VecModel::from(changes)),
            diff_open: self.diff_open,
            stale: self.stale,
            error: self.error.clone(),
            loading: self.loading,
            saving: self.saving,
            can_edit: self.can_edit(),
            can_duplicate,
            can_save: self.can_save(),
            confirm: match self.confirm {
                Confirm::None => 0,
                Confirm::Close => 1,
                Confirm::Switch => 2,
            },
            draft_error: self.draft_error.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(t: &str) -> Doc {
        serde_json::from_str(t).unwrap()
    }
    fn src() -> Source {
        Source { db: "shop".into(), coll: "orders".into() }
    }

    #[test]
    fn prefs_read_like_0_6_0() {
        assert_eq!(read_width(None), 360.0);
        assert_eq!(read_width(Some("100")), MIN_W);
        assert_eq!(read_width(Some("500.7")), 500.0);
        assert_eq!(read_width(Some("x")), 360.0);
        assert!(read_pinned(Some("true")));
        assert!(!read_pinned(Some("1")));
    }

    #[test]
    fn json_text_follows_the_shown_document() {
        let mut p = PeekState::default();
        let text = |p: &PeekState| p.data(false, 360.0, 1, true).text.to_string();
        let a = doc(r#"{"_id":1,"a":1}"#);
        let seq = p.begin_load(a.clone(), src(), false);
        assert_eq!(text(&p), "");
        p.finish_load(seq, Ok(a.clone()));
        assert_eq!(text(&p), p.json());
        assert!(text(&p).contains("\"a\": 1"));
        assert!(p.show_ref(doc(r#"{"_id":2,"b":2}"#), src(), "user"));
        assert!(text(&p).contains("\"b\": 2"));
        assert!(p.back());
        assert_eq!(text(&p), p.json());
        p.start_edit();
        p.set_draft_text(r#"{"_id":1,"a":3}"#);
        let (_, _, _, after) = p.save_request().unwrap();
        assert!(p.save_done(Ok(after)));
        assert!(text(&p).contains("\"a\": 3"), "the saved document");
        let seq = p.begin_load(a.clone(), src(), false);
        p.finish_load(seq, Err(Msg::default()));
        assert_eq!(text(&p), "", "a failed load shows no text");
        p.reset();
        assert_eq!(text(&p), "");
    }

    #[test]
    fn read_only_sessions_get_no_edit() {
        let mut p = PeekState { read_only: true, ..PeekState::default() };
        let row = doc(r#"{"_id":1,"a":1}"#);
        let seq = p.begin_load(row.clone(), src(), true);
        p.finish_load(seq, Ok(row));
        assert!(!p.can_edit());
        assert!(!p.edit, "\"e\" opens the drawer read-only");
        p.start_edit();
        assert!(!p.edit);
    }

    #[test]
    fn load_edit_diff_and_save() {
        let mut p = PeekState::default();
        let row = doc(r#"{"_id":1,"a":1}"#);
        let seq = p.begin_load(row.clone(), src(), false);
        assert!(p.open && p.loading);
        p.finish_load(seq + 1, Ok(doc("{}")));
        assert!(p.loading, "a stale load is ignored");
        p.finish_load(seq, Ok(row.clone()));
        assert!(p.can_edit());
        p.start_edit();
        assert!(p.edit && !p.dirty() && !p.can_save());
        p.set_draft_text(r#"{"_id":1,"a":2}"#);
        assert!(p.dirty() && p.can_save());
        assert_eq!(p.changes().len(), 1);
        p.set_draft_text("{");
        assert!(!p.can_save());
        assert_eq!(p.draft_error.key, "err_doc_syntax");
        p.set_draft_text(r#"{"_id":1,"a":2}"#);
        let (id, s, before, after) = p.save_request().unwrap();
        assert_eq!((id.as_str(), s.coll.as_str()), ("1", "orders"));
        assert_eq!(before, row);
        assert!(p.save_request().is_none(), "one save at a time");
        assert!(p.save_done(Ok(after.clone())));
        assert!(!p.edit);
        assert_eq!(p.doc.as_ref(), Some(&after));
    }

    #[test]
    fn closing_or_switching_with_unsaved_edits_asks_first() {
        let mut p = PeekState::default();
        let seq = p.begin_load(doc(r#"{"_id":1,"a":1}"#), src(), true);
        p.finish_load(seq, Ok(doc(r#"{"_id":1,"a":1}"#)));
        assert!(p.edit, "opened for editing");
        p.set_draft_text(r#"{"_id":1,"a":5}"#);
        assert!(!p.request_close());
        assert_eq!(p.confirm, Confirm::Close);
        p.confirm_stay();
        assert_eq!(p.confirm, Confirm::None);
        assert_eq!(p.follow(doc(r#"{"_id":2}"#)), None);
        assert_eq!(p.confirm, Confirm::Switch);
        p.discard();
        assert_eq!(p.continue_pending(), Next::Load(doc(r#"{"_id":2}"#)));
        assert_eq!(p.follow(doc(r#"{"_id":1,"a":9}"#)), None, "the same document is not reloaded");
    }

    #[test]
    fn references_build_a_trail_and_back_returns() {
        let mut p = PeekState::default();
        let seq = p.begin_load(doc(r#"{"_id":1,"user":{"$oid":"64b000000000000000000001"}}"#), src(), false);
        p.finish_load(seq, Ok(doc(r#"{"_id":1,"user":{"$oid":"64b000000000000000000001"}}"#)));
        assert!(p.show_ref(doc(r#"{"_id":{"$oid":"64b000000000000000000001"},"name":"a"}"#), Source { db: "shop".into(), coll: "users".into() }, "user"));
        assert!(p.ref_mode && p.can_back());
        assert_eq!(p.crumbs(), "orders › user → users / …0001");
        assert!(p.back());
        assert!(!p.ref_mode);
        assert_eq!(p.source.as_ref().unwrap().coll, "orders");
        assert!(p.crumbs().is_empty());
        // Followed with the drawer closed: Back closes it again.
        let mut q = PeekState::default();
        q.show_ref(doc(r#"{"_id":2}"#), src(), "x");
        assert!(q.back());
        assert!(!q.open);
    }

    #[test]
    fn sync_reloads_clean_and_flags_dirty() {
        let mut p = PeekState::default();
        let row = doc(r#"{"_id":1,"a":1}"#);
        let seq = p.begin_load(row.clone(), src(), false);
        p.finish_load(seq, Ok(row.clone()));
        assert_eq!(p.sync_target().as_deref(), Some("1"));
        assert_eq!(p.sync_row(Some(row.clone())), None, "unchanged row");
        let changed = doc(r#"{"_id":1,"a":2}"#);
        assert_eq!(p.sync_row(Some(changed.clone())), Some(changed.clone()));
        p.start_edit();
        p.set_draft_text(r#"{"_id":1,"a":3}"#);
        assert_eq!(p.sync_row(None), None);
        assert!(p.stale && p.open, "a dirty drawer stays, flagged");
        p.discard();
        p.sync_row(None);
        assert!(!p.open, "a clean drawer closes when its document is gone");
    }

    #[test]
    fn fields_expand_and_follow_targets() {
        let mut p = PeekState::default();
        let d = doc(r#"{"_id":1,"meta":{"x":1},"userId":{"$oid":"64b000000000000000000001"}}"#);
        let seq = p.begin_load(d.clone(), src(), false);
        p.finish_load(seq, Ok(d));
        let f = p.fields();
        assert_eq!(f.len(), 2);
        assert!(f[0].expandable && !f[0].open);
        assert!(f[1].followable);
        p.toggle(0);
        let f = p.fields();
        assert_eq!(f.len(), 3);
        assert_eq!((f[1].key.as_str(), f[1].depth), ("x", 1));
        assert_eq!(p.field_at(2).unwrap().0, "userId");
        assert_eq!(p.short_id(), "1");
    }
}
