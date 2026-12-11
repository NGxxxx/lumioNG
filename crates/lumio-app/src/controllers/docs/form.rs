//! Document form (port of `DocumentForm.svelte` + `stores/activeDocumentForm`): insert, edit and
//! duplicate one document in the field tree or as JSON text. The tree model is the source of truth;
//! the JSON text is derived lazily (only when the JSON tab is opened) and parsed back on switch / Save.
//!
//! Each write adds a command-log line (`Docs::set_log`) and an undo
//! entry (`Docs::set_on_undo`: insert → the document with its server `_id`, replace → the before-image
//! read just before). Field-name suggestions for the root "add field" row come from a 50-document
//! sample (cached per collection). On an encrypting (CSFLE) session the form
//! marks stored-ciphertext fields "Encrypted", offers "Encrypt with key…" per field, and a refused
//! replace that would store an encrypted field as plain text asks (destructive gate) and retries with
//! `store_plaintext`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use lumio_core::services::{csfle, mutation, query};
use lumio_core::state::AppState;
use lumio_domain::doc::Doc;
use lumio_domain::doc_diff::{diff_docs, format_change};
use lumio_domain::docparse::parse_document_text;
use lumio_domain::confirm_policy::{DestructiveOp, DestructiveTarget};
use lumio_core::csfle::DataKeyInfo;
use lumio_domain::csfle::{ciphertext_paths, plaintext_required_paths};
use lumio_domain::extjson::is_encrypted_binary;
use lumio_domain::mongosh::{insert_cmd, replace_cmd};
use lumio_domain::schema::{infer_schema, top_level_field_names};
use lumio_domain::undo::UndoKind;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::tree::{addable_type_names, Input, Row, TreeModel};
use super::{editor, Docs};
use crate::controllers::nav::WorkId;
use crate::controllers::toasts;
use crate::bridge::lock;
use crate::msg::{error_msg, msg};
use crate::{AppWindow, DocFormUi, Msg, ToastLevel, TreeRowData};

/// Documents sampled for the insert skeleton.
const SAMPLE_SIZE: i64 = 100;
const SAMPLE_TIMEOUT_MS: u64 = 10_000;
/// Documents sampled for field-name suggestions.
const FIELD_SAMPLE_SIZE: i64 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormMode {
    Insert,
    Edit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Tree,
    Json,
}

/// The open document tabs' forms; only the shown one is pushed to `DocFormUi`.
#[derive(Default)]
pub struct Forms {
    pub map: std::collections::HashMap<WorkId, FormState>,
    pub shown: Option<WorkId>,
}

impl Forms {
    pub fn shown(&self) -> Option<&FormState> {
        self.shown.and_then(|id| self.map.get(&id))
    }

    pub fn shown_mut(&mut self) -> Option<&mut FormState> {
        self.shown.and_then(|id| self.map.get_mut(&id))
    }

    fn by_gen(&self, generation: u64) -> Option<&FormState> {
        self.map.values().find(|f| f.generation == generation)
    }

    fn by_gen_mut(&mut self, generation: u64) -> Option<&mut FormState> {
        self.map.values_mut().find(|f| f.generation == generation)
    }
}

pub struct FormState {
    /// The document work tab.
    pub id: WorkId,
    pub session: String,
    pub db: String,
    pub coll: String,
    pub mode: FormMode,
    pub tree: TreeModel,
    /// Edit mode: the document as it was opened (changes are diffed against it).
    baseline: Option<Doc>,
    view: View,
    /// The JSON text must be regenerated from the tree before it is shown.
    text_dirty: bool,
    /// The JSON text was edited: the tree must be re-parsed from it.
    tree_dirty: bool,
    saving: bool,
    /// The user touched the form (a late skeleton must not overwrite it).
    touched: bool,
    error: Option<(Msg, String)>,
    json_valid: bool,
    json_fields: usize,
    /// Generation of this form: async results for an older form are dropped.
    generation: u64,
    /// Sampled top-level field names of the collection (without `_id`).
    field_names: Vec<String>,
    /// The session encrypts (CSFLE): "Encrypt with key…" and the edit warning show.
    csfle_on: bool,
    /// Paths stored as ciphertext ("Encrypted" badges).
    encrypted: HashSet<String>,
    /// An undo rewrote or removed this very document while the form is open.
    changed_by_undo: bool,
    encrypt: Option<EncryptState>,
}

/// The "Encrypt with key…" dialog of one field (EncryptValueDialog).
#[derive(Debug, Clone)]
struct EncryptState {
    row_path: String,
    segments: Vec<lumio_domain::edit_tree::PathSegment>,
    value: serde_json::Value,
    keys: Option<Vec<DataKeyInfo>>,
    busy: bool,
    error: Option<Msg>,
}

thread_local! {
    /// Set while the form itself loads text into the editor (not a user edit).
    static LOADING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn offset(ms: i64) -> i32 {
    crate::local_time::utc_offset_minutes(ms)
}

/// Characters of a long string shown in its field-tree preview (at most 12 wrapped lines show);
/// a click edits the whole value. Megabyte strings were copied and shaped on every push.
/// Read-only summaries (code, symbols…) are capped the same way.
const MULTILINE_PREVIEW: usize = 2000;

fn multiline_preview(text: &str) -> std::borrow::Cow<'_, str> {
    match text.char_indices().nth(MULTILINE_PREVIEW) {
        Some((cut, _)) => format!("{}…", &text[..cut]).into(),
        None => text.into(),
    }
}

fn row_data(r: &Row, hit: bool, csfle: Option<(&serde_json::Value, &HashSet<String>)>) -> TreeRowData {
    let (encrypted, encryptable) = match csfle {
        Some((doc, enc)) if !r.adder => {
            let value = lumio_domain::edit_tree::get_at_path(doc, &r.segments);
            (enc.contains(&r.path), !r.locked && value.is_some_and(|v| !is_encrypted_binary(v)))
        }
        _ => (false, false),
    };
    TreeRowData {
        encrypted,
        encryptable,
        kind: i32::from(r.adder),
        key: r.key.as_str().into(),
        depth: r.depth as i32,
        badge: r.badge.as_str().into(),
        input: match r.input {
            Input::None => 0,
            Input::Line => 1,
            Input::Bool => 2,
            Input::Multiline => 3,
        },
        text: match r.input {
            Input::Multiline => multiline_preview(&r.text).as_ref().into(),
            _ => r.text.as_str().into(),
        },
        cut: r.input == Input::Multiline && r.text.chars().nth(MULTILINE_PREVIEW).is_some(),
        summary: multiline_preview(&r.summary).replace('\n', "↵").into(),
        expandable: r.expandable,
        open: r.open,
        locked: r.locked,
        removable: r.removable,
        error: r.error.map(|e| msg(e, &[])).unwrap_or_default(),
        is_array: r.is_array,
        nested_json: r.nested_json,
        hit,
    }
}

impl Docs {
    /// Document tab `id`: a new document of `db.coll` (a skeleton from a sample once it arrives).
    pub fn open_insert(self: &Arc<Self>, id: WorkId, session: &str, db: &str, coll: &str) {
        let generation = self.open_form(id, session, db, coll, FormMode::Insert, Doc::new());
        self.load_extras(generation, None);
        let (core, s, d, c) = (self.b.core.clone(), session.to_string(), db.to_string(), coll.to_string());
        let me = self.clone();
        self.b.run(
            async move { query::sample_documents(s, d, c, None, SAMPLE_SIZE, Some(SAMPLE_TIMEOUT_MS), core.clone(), core.state::<AppState>()).await },
            move |ui, res| {
                let Ok(raw) = res else { return }; // no sample: start from an empty document
                let docs: Vec<Doc> = raw.iter().filter_map(|r| serde_json::from_str(r.get()).ok()).collect();
                {
                    let mut st = lock(&me.forms);
                    let Some(f) = st.by_gen_mut(generation).filter(|f| !f.touched) else { return };
                    f.tree.set_doc(lumio_domain::skeleton::skeleton_from_sample(&docs));
                    f.text_dirty = true;
                }
                me.push_form(ui);
            },
        );
    }

    /// Document tab `id`: an existing document (ExtJSON object) for Save = replace.
    pub fn open_edit(self: &Arc<Self>, id: WorkId, session: &str, db: &str, coll: &str, doc: Doc) {
        let doc_id = lumio_domain::docid::id_json(&doc);
        let generation = self.open_form(id, session, db, coll, FormMode::Edit, doc);
        self.load_extras(generation, doc_id.map(Extra::EncryptedOf));
    }

    /// Document tab `id`: a copy of `doc` without its `_id`, for Save = insert. On an encrypting
    /// session the source is re-read without decrypting, so the stored ciphertext is copied verbatim
    /// (replacing the form's copy unless it was touched); when that read
    /// fails the form closes with an error (plain text would be written otherwise).
    pub fn open_duplicate(self: &Arc<Self>, id: WorkId, session: &str, db: &str, coll: &str, doc: &Doc) {
        let generation = self.open_form(id, session, db, coll, FormMode::Insert, lumio_domain::skeleton::duplicate_for_insert(doc));
        self.load_extras(generation, lumio_domain::docid::id_json(doc).map(Extra::RawCopyOf));
    }

    fn open_form(self: &Arc<Self>, id: WorkId, session: &str, db: &str, coll: &str, mode: FormMode, doc: Doc) -> u64 {
        let generation = GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let baseline = (mode == FormMode::Edit).then(|| doc.clone());
        let state = FormState {
            id,
            session: session.into(),
            db: db.into(),
            coll: coll.into(),
            mode,
            tree: TreeModel::new(doc, offset),
            baseline,
            view: View::Tree,
            text_dirty: true,
            tree_dirty: false,
            saving: false,
            touched: false,
            error: None,
            json_valid: true,
            json_fields: 0,
            generation,
            field_names: lock(&self.field_cache).get(&(session.to_string(), db.to_string(), coll.to_string())).cloned().unwrap_or_default(),
            csfle_on: false,
            encrypted: HashSet::new(),
            changed_by_undo: false,
            encrypt: None,
        };
        lock(&self.forms).map.insert(id, state);
        let me = self.clone();
        self.b.with_ui(|ui| editor::create(ui, id, move || me.json_edited(id)));
        generation
    }

    /// Background extras of a freshly opened form: field-name suggestions (sampled once per
    /// collection) and, on an encrypting session, the encrypted paths / the raw copy for Duplicate.
    fn load_extras(self: &Arc<Self>, generation: u64, extra: Option<Extra>) {
        let Some((session, db, coll)) = lock(&self.forms).by_gen(generation).map(|f| (f.session.clone(), f.db.clone(), f.coll.clone())) else {
            return;
        };
        let key = (session.clone(), db.clone(), coll.clone());
        if !lock(&self.field_cache).contains_key(&key) {
            let (core, s, d, c) = (self.b.core.clone(), session.clone(), db.clone(), coll.clone());
            let me = self.clone();
            self.b.run(
                async move { query::sample_documents(s, d, c, Some("{}".into()), FIELD_SAMPLE_SIZE, Some(SAMPLE_TIMEOUT_MS), core.clone(), core.state::<AppState>()).await },
                move |ui, res| {
                    let Ok(raw) = res else { return }; // best effort, as 0.6.0
                    let docs: Vec<Doc> = raw.iter().filter_map(|r| serde_json::from_str(r.get()).ok()).collect();
                    let names = field_names_of(&docs);
                    lock(&me.field_cache).insert(key, names.clone());
                    if let Some(f) = lock(&me.forms).by_gen_mut(generation) {
                        f.field_names = names;
                    }
                    me.push_form(ui);
                },
            );
        }
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run(
            async move {
                let state = core.state::<AppState>();
                if !csfle::csfle_session_enabled(session.clone(), state.clone()).await.unwrap_or(false) {
                    return Ok((false, None));
                }
                match extra {
                    None => Ok((true, None)),
                    Some(Extra::EncryptedOf(id)) => csfle::csfle_encrypted_paths(session, db, coll, id, state).await.map(|p| (true, Some(ExtraResult::Paths(p)))),
                    Some(Extra::RawCopyOf(id)) => query::find_raw_by_ids(session, db, coll, vec![id], state)
                        .await
                        .map(|raw| (true, raw.first().and_then(|t| serde_json::from_str::<Doc>(t).ok()).map(ExtraResult::Raw))),
                }
            },
            move |ui, res: Result<(bool, Option<ExtraResult>), lumio_core::error::AppError>| {
                let mut st = lock(&me.forms);
                let Some(f) = st.by_gen_mut(generation) else { return };
                match res {
                    Ok((on, found)) => {
                        f.csfle_on = on;
                        match found {
                            Some(ExtraResult::Paths(p)) => f.encrypted = p.into_iter().collect(),
                            Some(ExtraResult::Raw(raw)) => {
                                f.encrypted = ciphertext_paths(&serde_json::Value::Object(raw.clone())).into_iter().collect();
                                if !f.touched {
                                    f.tree.set_doc(lumio_domain::skeleton::duplicate_for_insert(&raw));
                                    f.text_dirty = true;
                                }
                            }
                            None => {}
                        }
                        drop(st);
                        me.push_form(ui);
                    }
                    Err(e) => {
                        // Duplicate on an encrypting session: never fall back to the decrypted copy.
                        let id = f.id;
                        drop(st);
                        me.close_document(id);
                        toasts::push(ui, ToastLevel::Error, msg("csfle_duplicate_failed", &[]));
                        let _ = e;
                    }
                }
            },
        );
    }

    /// An undo rewrote or removed documents `ids` (canonical `_id` JSON) of `db.coll`: an open edit
    /// form on one of them shows the "changed by undo" note (no reload — it may hold edits).
    pub fn note_undo(&self, session: &str, db: &str, coll: &str, ids: &[String]) {
        let hit = {
            let mut st = lock(&self.forms);
            let mut hit = false;
            for f in st.map.values_mut().filter(|f| f.mode == FormMode::Edit && f.session == session && f.db == db && f.coll == coll) {
                let id = f.baseline.as_ref().and_then(lumio_domain::docid::id_json);
                let h = id.is_some_and(|id| ids.contains(&id));
                f.changed_by_undo |= h;
                hit |= h;
            }
            hit
        };
        if hit {
            self.b.with_ui(|ui| self.push_form(ui));
        }
    }

    /// What `Nav` shows: the form of document tab `id` (`None`: no document tab on screen; the forms
    /// keep their state).
    /// The rows are rebuilt only when another tab shows.
    pub fn show_form(&self, id: Option<WorkId>) {
        {
            let mut st = lock(&self.forms);
            if st.shown == id {
                return;
            }
            st.shown = id;
        }
        self.b.with_ui(|ui| {
            editor::show(ui, id);
            close_long_edit(ui);
            if id.is_some() {
                self.push_form(ui);
            } else {
                clear_form_ui(ui);
            }
        });
    }

    /// `db.old` was renamed to `db.new`: the open forms on it save to the new name (their tabs follow in `Nav`).
    pub fn rename_forms(&self, session: &str, db: &str, old: &str, new: &str) {
        let shown_hit = {
            let mut st = lock(&self.forms);
            let shown = st.shown;
            let mut hit = false;
            for (id, f) in st.map.iter_mut().filter(|(_, f)| f.session == session && f.db == db && f.coll == old) {
                f.coll = new.into();
                hit |= Some(*id) == shown;
            }
            hit
        };
        if shown_hit {
            self.b.with_ui(|ui| self.push_form(ui));
        }
    }

    /// Document tab `id` closed: its form and editor are released.
    pub fn close_form(&self, id: WorkId) {
        let was_shown = {
            let mut st = lock(&self.forms);
            st.map.remove(&id);
            let was = st.shown == Some(id);
            if was {
                st.shown = None;
            }
            was
        };
        self.b.with_ui(|ui| {
            editor::remove(id);
            if was_shown {
                editor::show(ui, None);
                clear_form_ui(ui);
            }
        });
    }

    /// Save is possible on document tab `id` (0.6.0 `activeDocumentForm.canSave`).
    pub fn form_can_save(&self, id: WorkId) -> bool {
        lock(&self.forms).map.get(&id).is_some_and(|f| !f.saving && (f.view != View::Tree || f.tree.valid()))
    }

    /// `query.save` (Ctrl+S, toolbar Save) on the shown document tab.
    pub fn save_form(self: &Arc<Self>, id: WorkId) {
        if lock(&self.forms).shown == Some(id) {
            self.save();
        }
    }

    /// Closes document tab `id` (through `Nav` when linked).
    fn close_document(&self, id: WorkId) {
        match self.nav() {
            Some(nav) => nav.close_work(id),
            None => self.close_form(id),
        }
    }

    pub(super) fn wire_form(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<DocFormUi>();
        g.set_add_types(ModelRc::new(VecModel::from(addable_type_names().into_iter().map(SharedString::from).collect::<Vec<_>>())));
        let me = self.clone();
        g.on_toggle(move |i| me.tree_op(|t| t.toggle(i.max(0) as usize)));
        let me = self.clone();
        g.on_expand_all(move || me.tree_op(|t| t.toggle_expand_all()));
        let me = self.clone();
        g.on_remove(move |i| {
            me.touch();
            me.tree_op(|t| t.remove(i.max(0) as usize))
        });
        let me = self.clone();
        g.on_leaf_edited(move |i, text| me.leaf_edited(i.max(0) as usize, &text));
        let me = self.clone();
        g.on_add(move |i, name, ty| me.add(i.max(0) as usize, &name, ty.max(0) as usize));
        let me = self.clone();
        g.on_preview(move |i| {
            let text = lock(&me.forms).shown().and_then(|f| f.tree.nested_preview(i.max(0) as usize));
            if let Some(text) = text {
                me.b.with_ui(|ui| ui.global::<DocFormUi>().set_preview_text(text.into()));
            }
        });
        let me = self.clone();
        g.on_long_text(move |i| {
            let st = lock(&me.forms);
            st.shown().and_then(|f| f.tree.rows().get(i.max(0) as usize).map(|r| r.text.as_str().into())).unwrap_or_default()
        });
        let me = self.clone();
        g.on_search(move |q| me.search(Some(q.to_string()), 0));
        let me = self.clone();
        g.on_search_step(move |d| me.search(None, d));
        let me = self.clone();
        g.on_show_json(move || me.show_json());
        let me = self.clone();
        g.on_show_tree(move || me.show_tree());
        let me = self.clone();
        g.on_save(move || me.save());
        let me = self.clone();
        g.on_cancel(move || me.cancel_form());
        let me = self.clone();
        g.on_encrypt(move |i| me.open_encrypt(i.max(0) as usize));
        let me = self.clone();
        g.on_encrypt_run(move |key, alg| me.run_encrypt(key.max(0) as usize, alg == 1));
        let me = self.clone();
        g.on_encrypt_cancel(move || {
            if let Some(f) = lock(&me.forms).shown_mut() {
                if f.encrypt.as_ref().is_some_and(|e| e.busy) {
                    return;
                }
                f.encrypt = None;
            }
            if let Some(c) = me.csfle.get() {
                c.close_form();
            }
            me.b.with_ui(|ui| me.push_form(ui));
        });

        editor::wire(ui);
    }

    fn touch(&self) {
        if let Some(f) = lock(&self.forms).shown_mut() {
            f.touched = true;
        }
    }

    /// A structural tree change: rebuild every row.
    fn tree_op(&self, op: impl FnOnce(&mut TreeModel)) {
        {
            let mut st = lock(&self.forms);
            let Some(f) = st.shown_mut() else { return };
            op(&mut f.tree);
            f.text_dirty = true;
        }
        // Row indices move: the long string being edited closes.
        self.b.with_ui(|ui| {
            close_long_edit(ui);
            self.push_form(ui);
        });
    }

    /// A leaf edit keeps the row structure: only that row (and the status) changes, so the text
    /// field being typed into stays as it is.
    fn leaf_edited(&self, i: usize, text: &str) {
        let data = {
            let mut st = lock(&self.forms);
            let Some(f) = st.shown_mut() else { return };
            if !f.tree.edit_leaf(i, text) {
                return;
            }
            f.touched = true;
            f.text_dirty = true;
            let root = f.csfle_on.then(|| serde_json::Value::Object(f.tree.doc().clone()));
            row_data(&f.tree.rows()[i], f.tree.is_hit(i), root.as_ref().map(|r| (r, &f.encrypted)))
        };
        self.b.with_ui(|ui| {
            let g = ui.global::<DocFormUi>();
            let rows = g.get_rows();
            if let Some(v) = rows.as_any().downcast_ref::<VecModel<TreeRowData>>() {
                if i < v.row_count() {
                    v.set_row_data(i, data);
                }
            }
            self.push_status(ui);
        });
    }

    fn add(&self, i: usize, name: &str, ty: usize) -> Msg {
        let res = {
            let mut st = lock(&self.forms);
            let Some(f) = st.shown_mut() else { return Msg::default() };
            let r = f.tree.add(i, name, ty);
            if r.is_ok() {
                f.touched = true;
                f.text_dirty = true;
            }
            r
        };
        match res {
            Ok(()) => {
                self.b.with_ui(|ui| self.push_form(ui));
                Msg::default()
            }
            Err(e) => msg(e, &[]),
        }
    }

    fn search(&self, query: Option<String>, delta: i32) {
        let row = {
            let mut st = lock(&self.forms);
            let Some(f) = st.shown_mut() else { return };
            match query {
                Some(q) => f.tree.search(&q),
                None => f.tree.step(delta),
            }
        };
        self.b.with_ui(|ui| {
            self.push_form(ui);
            let g = ui.global::<DocFormUi>();
            g.set_scroll_row(row.map_or(-1, |r| r as i32));
            g.set_scroll_seq(g.get_scroll_seq().wrapping_add(1));
        });
    }

    /// Tab `id`'s JSON text was edited.
    fn json_edited(&self, id: WorkId) {
        if LOADING.with(|l| l.get()) {
            return;
        }
        let parsed = parse_document_text(&editor::text(id));
        {
            let mut st = lock(&self.forms);
            let Some(f) = st.map.get_mut(&id) else { return };
            f.tree_dirty = true;
            f.touched = true;
            f.json_valid = parsed.is_ok();
            if let Ok(d) = &parsed {
                f.json_fields = d.len();
            }
        }
        self.b.with_ui(|ui| self.push_status(ui));
    }

    fn load_editor(&self, ui: &AppWindow, id: WorkId, text: &str) {
        LOADING.with(|l| l.set(true));
        editor::load(id, ui, text);
        LOADING.with(|l| l.set(false));
    }

    fn show_json(&self) {
        let text = {
            let mut st = lock(&self.forms);
            let Some(f) = st.shown_mut() else { return };
            if f.view == View::Json {
                return;
            }
            f.view = View::Json;
            f.error = None;
            f.json_valid = true;
            f.json_fields = f.tree.field_count();
            if f.text_dirty {
                f.text_dirty = false;
                f.tree_dirty = false;
                Some((f.id, serde_json::to_string_pretty(&serde_json::Value::Object(f.tree.doc().clone())).unwrap_or_default()))
            } else {
                None
            }
        };
        self.b.with_ui(|ui| {
            if let Some((id, text)) = text {
                self.load_editor(ui, id, &text);
            }
            self.push_form(ui);
        });
    }

    /// Parses the editor text into the tree; `Err` keeps the JSON view with the error shown.
    fn sync_from_json(f: &mut FormState) -> Result<(), ()> {
        if !f.tree_dirty {
            return Ok(());
        }
        match parse_document_text(&editor::text(f.id)) {
            Ok(doc) => {
                f.tree.set_doc(doc);
                f.tree_dirty = false;
                Ok(())
            }
            Err(e) => {
                f.error = Some((msg(e.error, &[]), e.detail.unwrap_or_default()));
                Err(())
            }
        }
    }

    fn show_tree(&self) {
        {
            let mut st = lock(&self.forms);
            let Some(f) = st.shown_mut() else { return };
            if f.view == View::Tree {
                return;
            }
            f.error = None;
            if Self::sync_from_json(f).is_ok() {
                f.view = View::Tree;
            }
        }
        self.b.with_ui(|ui| self.push_form(ui));
    }

    /// "Encrypt with key…" on row `i`: opens the dialog and lists the key vault's data keys.
    fn open_encrypt(self: &Arc<Self>, i: usize) {
        let (session, generation) = {
            let mut st = lock(&self.forms);
            let Some(f) = st.shown_mut().filter(|f| f.csfle_on) else { return };
            let Some(r) = f.tree.rows().get(i).filter(|r| !r.adder && !r.locked) else { return };
            let Some(value) = lumio_domain::edit_tree::get_at_path(&serde_json::Value::Object(f.tree.doc().clone()), &r.segments).cloned() else { return };
            f.encrypt = Some(EncryptState { row_path: r.path.clone(), segments: r.segments.clone(), value, keys: None, busy: false, error: None });
            (f.session.clone(), f.generation)
        };
        if let Some(c) = self.csfle.get() {
            c.open_for_form(&session);
        }
        self.b.with_ui(|ui| self.push_form(ui));
        self.list_encrypt_keys(session, generation);
    }

    /// Lists the key vault's data keys into the encrypt dialog of form `generation`.
    fn list_encrypt_keys(self: &Arc<Self>, session: String, generation: u64) {
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run(async move { csfle::csfle_list_keys(session, core.state::<AppState>()).await }, move |ui, res| {
            if let Some(e) = lock(&me.forms).by_gen_mut(generation).and_then(|f| f.encrypt.as_mut()) {
                match res {
                    Ok(keys) => e.keys = Some(keys),
                    Err(err) => {
                        e.keys = Some(Vec::new());
                        e.error = Some(error_msg(&err));
                    }
                }
            }
            me.push_form(ui);
        });
    }

    /// A key was created from the dialog: lists the keys again.
    fn reload_encrypt_keys(self: &Arc<Self>) {
        let (session, generation) = {
            let mut st = lock(&self.forms);
            let Some(f) = st.shown_mut() else { return };
            let Some(e) = f.encrypt.as_mut() else { return };
            e.keys = None;
            (f.session.clone(), f.generation)
        };
        self.b.with_ui(|ui| self.push_form(ui));
        self.list_encrypt_keys(session, generation);
    }

    /// Links the create-key half of the encrypt dialog.
    pub fn set_csfle(self: &Arc<Self>, csfle: Arc<crate::controllers::server::csfle::Csfle>) {
        let me = self.clone();
        csfle.set_on_created(move || me.reload_encrypt_keys());
        let _ = self.csfle.set(csfle);
    }

    /// Encrypts the dialog's value with key `key` (index into the listed keys); the BinData replaces
    /// the field and the path is marked encrypted. Nothing is written until Save.
    fn run_encrypt(self: &Arc<Self>, key: usize, random: bool) {
        let job = {
            let mut st = lock(&self.forms);
            let Some(f) = st.shown_mut() else { return };
            let (session, generation) = (f.session.clone(), f.generation);
            let Some(e) = f.encrypt.as_mut().filter(|e| !e.busy) else { return };
            let Some(k) = e.keys.as_ref().and_then(|k| k.get(key)) else { return };
            e.busy = true;
            e.error = None;
            (session, generation, e.row_path.clone(), serde_json::to_string(&e.value).unwrap_or_default(), k.id.clone())
        };
        self.b.with_ui(|ui| self.push_form(ui));
        let (session, generation, row_path, value, key_id) = job;
        let algorithm = if random { "random" } else { "deterministic" }.to_string();
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run(
            async move { csfle::csfle_encrypt(session, value, Some(key_id), None, algorithm, core.state::<AppState>()).await },
            move |ui, res| {
                {
                    // The form that asked, and its dialog still on the same field.
                    let mut st = lock(&me.forms);
                    let shown = st.shown().is_some_and(|f| f.generation == generation);
                    let Some(f) = st.by_gen_mut(generation) else { return };
                    let Some(e) = f.encrypt.as_mut().filter(|e| e.row_path == row_path) else { return };
                    e.busy = false;
                    match res.map_err(|err| error_msg(&err)).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).map_err(|e| crate::msg::raw(e.to_string()))) {
                        Ok(v) => {
                            let (path, segments) = (e.row_path.clone(), e.segments.clone());
                            f.encrypt = None;
                            if let Some(c) = me.csfle.get().filter(|_| shown) {
                                c.close_form();
                            }
                            let doc = lumio_domain::edit_tree::set_at_path(&serde_json::Value::Object(f.tree.doc().clone()), &segments, v);
                            if let serde_json::Value::Object(doc) = doc {
                                f.tree.set_doc(doc);
                            }
                            f.encrypted.insert(path);
                            f.touched = true;
                            f.text_dirty = true;
                        }
                        Err(m) => e.error = Some(m),
                    }
                }
                me.push_form(ui);
            },
        );
    }

    /// Cancel (0.6.0 `oncancel`): closes the tab, not while saving.
    fn cancel_form(&self) {
        let Some(id) = lock(&self.forms).shown().filter(|f| !f.saving).map(|f| f.id) else { return };
        self.close_document(id);
    }

    fn save(self: &Arc<Self>) {
        if let Some(w) = self.prepare_save() {
            self.write(w);
        }
    }

    /// Validates the shown form and marks it saving; `None` when it cannot save now.
    pub(super) fn prepare_save(&self) -> Option<Write> {
        let job = {
            let mut st = lock(&self.forms);
            let f = st.shown_mut()?;
            if f.saving || (f.view == View::Tree && !f.tree.valid()) {
                return None;
            }
            f.error = None;
            if f.view == View::Json && Self::sync_from_json(f).is_err() {
                None
            } else {
                let id = match f.mode {
                    FormMode::Insert => Ok(None),
                    FormMode::Edit => f.baseline.as_ref().and_then(lumio_domain::docid::id_json).map(Some).ok_or(()),
                };
                match id {
                    Err(()) => {
                        f.error = Some((msg("document_form_no_id_error", &[]), String::new()));
                        None
                    }
                    Ok(id) => {
                        f.saving = true;
                        Some(Write { session: f.session.clone(), db: f.db.clone(), coll: f.coll.clone(), id, doc: f.tree.doc().clone(), generation: f.generation, store_plaintext: Vec::new() })
                    }
                }
            }
        };
        self.b.with_ui(|ui| self.push_form(ui));
        job
    }

    /// Runs one insert / replace: command-log line,
    /// undo entry, then closes the tab; a replace refused for encrypted fields asks to store them
    /// as plain text and retries.
    fn write(self: &Arc<Self>, w: Write) {
        let core = self.b.core.clone();
        let me = self.clone();
        let json = serde_json::to_string(&serde_json::Value::Object(w.doc.clone())).unwrap_or_default();
        let (s, d, c, id, plain) = (w.session.clone(), w.db.clone(), w.coll.clone(), w.id.clone(), w.store_plaintext.clone());
        self.b.run(
            async move {
                let state = core.state::<AppState>();
                let started = Instant::now();
                match id {
                    None => {
                        let res = mutation::insert_document(s.clone(), d, c, json, state).await;
                        (res.map(|new_id| (Some(new_id), None)), started.elapsed())
                    }
                    Some(id) => {
                        // The before-image is re-read from the server (the form may hold a projected copy).
                        let before = query::find_by_id(s.clone(), d.clone(), c.clone(), id.clone(), core.clone(), state.clone()).await.ok().flatten();
                        let started = Instant::now();
                        let plain = (!plain.is_empty()).then_some(plain);
                        let res = mutation::replace_document(s, d, c, id, json, plain, state).await;
                        (res.map(|()| (None, before)), started.elapsed())
                    }
                }
            },
            move |ui, (res, took)| me.write_done(ui, w, res, took),
        );
    }

    /// The server answered a write. A success is logged, gets its undo entry and makes the collection's next
    /// view fresh even when the tab was closed meanwhile; only then the tab closes (0.6.0 `onsaved`:
    /// `bumpCollection` + `closeWork`). A failure is shown in the form, if it is still open.
    pub(super) fn write_done(self: &Arc<Self>, ui: &AppWindow, w: Write, res: WriteResult, took: std::time::Duration) {
        let tab = lock(&self.forms).by_gen_mut(w.generation).map(|f| {
            f.saving = false;
            f.id
        });
        let json = serde_json::to_string(&serde_json::Value::Object(w.doc.clone())).unwrap_or_default();
        match res {
            Ok((new_id, before)) => {
                let ms = took.as_millis() as u64;
                let kind = match &w.id {
                    None => {
                        self.log_write(&w.session, insert_cmd(&w.coll, &json), ms);
                        let mut doc = w.doc.clone();
                        if let Some(v) = new_id.as_deref().and_then(|t| serde_json::from_str(t).ok()) {
                            doc.insert("_id".into(), v);
                        }
                        doc.contains_key("_id").then_some(UndoKind::Insert { doc })
                    }
                    Some(id) => {
                        self.log_write(&w.session, replace_cmd(&w.coll, id, &json), ms);
                        before.and_then(|b| serde_json::from_str::<Doc>(&b).ok()).map(|before| UndoKind::Replace { before, after: w.doc.clone() })
                    }
                };
                match kind {
                    // The undo toast ("Inserted document · Undo") says what happened.
                    Some(kind) => self.record_undo(&w.session, &w.db, &w.coll, kind),
                    None => {
                        let ns = format!("{}.{}", w.db, w.coll);
                        let m = if w.id.is_none() { msg("docs_document_inserted", &[&ns]) } else { msg("docs_document_saved", &[]) };
                        toasts::push(ui, ToastLevel::Info, m);
                    }
                }
                match self.nav() {
                    Some(nav) => {
                        nav.bump_collection(&w.session, &w.db, &w.coll);
                        if let Some(tab) = tab {
                            nav.close_work(tab);
                        }
                    }
                    None => {
                        if let Some(tab) = tab {
                            self.close_form(tab);
                        }
                        self.changed(ui, &w.session, &w.db, &w.coll);
                    }
                }
            }
            Err(e) => {
                let Some(tab) = tab else { return };
                if let Some(f) = lock(&self.forms).map.get_mut(&tab) {
                    f.error = Some((error_msg(&e), String::new()));
                }
                let paths = w.id.as_ref().and(plaintext_required_paths(&crate::msg::raw_error_text(&e)));
                self.push_form(ui);
                if let Some(paths) = paths.filter(|_| w.store_plaintext.is_empty()) {
                    self.ask_store_plaintext(w, paths);
                }
            }
        }
    }

    /// A changed encrypted field may only be stored as plain text after an explicit (PROD: typed)
    /// confirmation.
    fn ask_store_plaintext(self: &Arc<Self>, w: Write, paths: Vec<String>) {
        let target = DestructiveTarget { db: w.db.clone(), coll: Some(w.coll.clone()), index: None, colls: Vec::new(), opid: None };
        let mut req = super::gate::Request::new(DestructiveOp::StorePlaintext, target, self.env_of(&w.session));
        req.detail = paths.join(", ");
        let me = self.clone();
        self.gate.request(
            req,
            Box::new(move |ui| {
                {
                    let mut st = lock(&me.forms);
                    let Some(f) = st.by_gen_mut(w.generation) else { return };
                    f.saving = true;
                    f.error = None;
                }
                me.push_form(ui);
                me.write(Write { store_plaintext: paths, ..w });
            }),
        );
    }

    fn push_status(&self, ui: &AppWindow) {
        let st = lock(&self.forms);
        let Some(f) = st.shown() else { return };
        let g = ui.global::<DocFormUi>();
        g.set_tree_valid(f.tree.valid());
        g.set_json_valid(f.json_valid);
        g.set_field_count(if f.view == View::Json { f.json_fields } else { f.tree.field_count() } as i32);
        let changes: Vec<SharedString> = match (&f.baseline, f.view) {
            (Some(base), View::Tree) => diff_docs(base, f.tree.doc()).iter().map(|c| format_change(c).into()).collect(),
            _ => Vec::new(),
        };
        g.set_changes(ModelRc::new(VecModel::from(changes)));
    }

    /// Pushes the whole form to the window. UI thread only.
    pub(super) fn push_form(&self, ui: &AppWindow) {
        {
            let st = lock(&self.forms);
            let Some(f) = st.shown() else { return };
            let g = ui.global::<DocFormUi>();
            g.set_ns(format!("{}.{}", f.db, f.coll).into());
            g.set_insert_mode(f.mode == FormMode::Insert);
            g.set_view(if f.view == View::Tree { "tree" } else { "json" }.into());
            let root = f.csfle_on.then(|| serde_json::Value::Object(f.tree.doc().clone()));
            let csfle = root.as_ref().map(|r| (r, &f.encrypted));
            let rows: Vec<TreeRowData> = f.tree.rows().iter().enumerate().map(|(i, r)| row_data(r, f.tree.is_hit(i), csfle)).collect();
            g.set_rows(ModelRc::new(VecModel::from(rows)));
            let present: Vec<&String> = f.tree.doc().keys().collect();
            let names: Vec<&String> = f.field_names.iter().filter(|n| !present.contains(n)).collect();
            g.set_field_suggestions(crate::controllers::suggest::labels(&names));
            g.set_csfle_warning(f.csfle_on && f.mode == FormMode::Edit);
            g.set_changed_note(f.changed_by_undo);
            let e = f.encrypt.as_ref();
            g.set_encrypt_open(e.is_some());
            g.set_encrypt_path(e.map(|e| e.row_path.as_str()).unwrap_or_default().into());
            g.set_encrypt_loading(e.is_some_and(|e| e.keys.is_none()));
            g.set_encrypt_busy(e.is_some_and(|e| e.busy));
            let keys: Vec<SharedString> = e.and_then(|e| e.keys.as_ref()).map(|k| k.iter().map(|k| crate::controllers::server::csfle::key_name(k).into()).collect()).unwrap_or_default();
            g.set_encrypt_keys(ModelRc::new(VecModel::from(keys)));
            g.set_encrypt_error(e.and_then(|e| e.error.clone()).unwrap_or_default());
            g.set_all_expanded(f.tree.all_expanded());
            let (n, cur) = f.tree.matches();
            g.set_match_count(n as i32);
            g.set_match_index(cur.map_or(-1, |c| c as i32));
            let (err, detail) = f.error.clone().unwrap_or_default();
            g.set_error(err);
            g.set_error_detail(detail.into());
            g.set_saving(f.saving);
        }
        self.push_status(ui);
    }
}

/// Drops the rows (and lists) of the last form shown when no form is on screen, so a closed
/// heavy document is not kept by the window. UI thread only.
/// Closes the long-string editor and drops its copy of the value.
fn close_long_edit(ui: &AppWindow) {
    let g = ui.global::<DocFormUi>();
    g.set_long_edit(-1);
    g.set_long_edit_text(Default::default());
}

fn clear_form_ui(ui: &AppWindow) {
    close_long_edit(ui);
    let g = ui.global::<DocFormUi>();
    g.set_rows(ModelRc::default());
    g.set_changes(ModelRc::default());
    g.set_field_suggestions(ModelRc::default());
    g.set_encrypt_keys(ModelRc::default());
    g.set_preview_text(Default::default());
}

/// What a form's background extras read besides the CSFLE flag.
enum Extra {
    /// Edit: the stored ciphertext paths of the document with this `_id`.
    EncryptedOf(String),
    /// Duplicate: the stored (not decrypted) copy of the document with this `_id`.
    RawCopyOf(String),
}

enum ExtraResult {
    Paths(Vec<String>),
    Raw(Doc),
}

/// New `_id` of an insert, or the before-image of a replace.
type WriteResult = Result<(Option<String>, Option<String>), lumio_core::error::AppError>;

/// One insert (`id: None`) or replace by `_id`.
pub(super) struct Write {
    session: String,
    db: String,
    coll: String,
    id: Option<String>,
    doc: Doc,
    generation: u64,
    /// Encrypted paths confirmed to be stored as plain text.
    store_plaintext: Vec<String>,
}

/// Top-level field names of a sample, without `_id`.
pub fn field_names_of(docs: &[Doc]) -> Vec<String> {
    let paths: Vec<String> = infer_schema(docs).fields.into_iter().map(|f| f.path).collect();
    top_level_field_names(&paths, &["_id"])
}

/// Test access to the shown tab's JSON editor text (what the user sees / types).
#[cfg(test)]
pub(super) fn editor_text(docs: &Docs) -> String {
    lock(&docs.forms).shown.map(editor::text).unwrap_or_default()
}

/// Replaces the shown tab's editor text as if the user typed it.
#[cfg(test)]
pub(super) fn set_editor_text(docs: &Docs, text: &str) {
    let shown = lock(&docs.forms).shown;
    if let Some(id) = shown {
        editor::type_text(id, text);
    }
}

impl Docs {
    /// Test hook: the shown form's Save, answered by the server with success.
    #[cfg(test)]
    pub(super) fn save_succeeded(self: &Arc<Self>, ui: &AppWindow) {
        if let Some(w) = self.prepare_save() {
            let new_id = Some("{\"$oid\":\"507f1f77bcf86cd799439099\"}".to_string());
            self.write_done(ui, w, Ok((new_id, None)), std::time::Duration::ZERO);
        }
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn a_long_string_preview_keeps_its_start_and_marks_the_cut() {
        assert_eq!(multiline_preview("a\nb"), "a\nb");
        let long = "ư".repeat(MULTILINE_PREVIEW + 5);
        let p = multiline_preview(&long);
        assert_eq!(p.chars().count(), MULTILINE_PREVIEW + 1);
        assert!(p.ends_with("ư…"));
        assert_eq!(multiline_preview(&"x".repeat(MULTILINE_PREVIEW)), "x".repeat(MULTILINE_PREVIEW), "exactly the limit is not cut");
    }
}
