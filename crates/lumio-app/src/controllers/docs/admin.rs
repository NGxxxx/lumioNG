//! Collection admin screen (ports of `IndexPanel` + `IndexCreateForm` + store `indexView`,
//! `SearchIndexPanel` + `searchIndexView`, `SchemaPanel` + `collectionSchema`,
//! `CollectionInfoPanel` + `collectionInfo`, and `ValidatorEditor` + `validatorEditor`).
//!
//! Dropping a visible, unprotected index on a server that can hide indexes first suggests hiding it.
//! The Search tab only shows on Atlas: a `*.mongodb.net` connection, else an `atlas_version` probe
//! remembered per session (a failed probe is not remembered). The validator editor has the field tree and the JSON text, synced both
//! ways (`validator::ValidatorModel`); "Open violators" closes the screen and opens a Query tab
//! through [`Docs::set_on_open_query`]. Difference from 0.6.0: no command-log entries.

use std::collections::HashMap;
use std::sync::Arc;

use lumio_core::services::{admin, index, query, search_index, server, stats};
use lumio_core::state::AppState;
use lumio_domain::atlas::{parse_search_index_list, search_templates, validate_search_definition, SearchDefinitionProblem, SearchIndexRow, SearchIndexType};
use lumio_domain::confirm_policy::{DestructiveOp, DestructiveTarget};
use lumio_domain::doc::Doc;
use lumio_domain::index_usage::{build_index_rows, data_days, parse_index_stats, parse_server_traits, parse_shard_key, unused_summary, IndexRow, IndexStatus, Topology, LOW_CONFIDENCE_DAYS};
use lumio_domain::indexes::{build_index_keys, describe_keys, parse_index_list, validate_index_fields, IndexField};
use lumio_domain::schema::infer_schema;
use lumio_domain::stats::{format_bytes, format_count, format_percent, parse_coll_options, parse_coll_stats};
use slint::{ComponentHandle, ModelRc, VecModel};

use super::gate::Request;
use super::validator::{JsonProblem, ValidatorModel};
use super::Docs;
use crate::bridge::lock;
use crate::msg::{error_msg, msg, raw};
use crate::{AdminUi, AppWindow, IndexFieldRow, IndexRowData, InfoRow, Msg, SchemaRowData, SchemaTreeRow, SearchRowData};

const SAMPLE_TIMEOUT_MS: u64 = 30_000;

pub struct AdminState {
    session: String,
    db: String,
    coll: String,
    /// "schema" | "indexes" | "info".
    view: &'static str,
    /// This pane's load token: results of an earlier pane (another view / collection) are dropped.
    seq: u64,
    rows: Vec<IndexRow>,
    can_hide: bool,
    fields: Vec<(String, bool)>,
    search: Vec<SearchIndexRow>,
    /// Edit mode of the search editor: the index name.
    search_editing: Option<String>,
    /// Stored validator text (what Save sends when it was not edited).
    validator_stored: Option<String>,
    /// The open validator editor.
    validator: Option<ValidatorModel>,
}

static PANE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn now_ms() -> f64 {
    crate::controllers::now_ms() as f64
}

fn status_key(s: IndexStatus) -> &'static str {
    match s {
        IndexStatus::InUse => "inUse",
        IndexStatus::Rare => "rare",
        IndexStatus::Unused => "unused",
        IndexStatus::Hidden => "hidden",
        IndexStatus::ProtectedId => "protectedId",
        IndexStatus::ProtectedUnique => "protectedUnique",
        IndexStatus::ProtectedTtl => "protectedTtl",
        IndexStatus::ProtectedShardKey => "protectedShardKey",
    }
}

fn protected(s: IndexStatus) -> bool {
    matches!(s, IndexStatus::ProtectedId | IndexStatus::ProtectedUnique | IndexStatus::ProtectedTtl | IndexStatus::ProtectedShardKey)
}

fn problem_key(p: SearchDefinitionProblem) -> &'static str {
    match p {
        SearchDefinitionProblem::Empty => "search_index_problem_empty",
        SearchDefinitionProblem::Json => "search_index_problem_json",
        SearchDefinitionProblem::Object => "search_index_problem_object",
        SearchDefinitionProblem::SearchMappings => "search_index_problem_searchMappings",
        SearchDefinitionProblem::VectorFields => "search_index_problem_vectorFields",
    }
}

fn info(key: &str, value: String) -> InfoRow {
    InfoRow { label: msg(key, &[]), value: value.into() }
}

/// Validator JSON (pretty) from the `listCollections` options.
fn pretty(json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(json).ok().and_then(|v| serde_json::to_string_pretty(&v).ok()).unwrap_or_else(|| json.to_string())
}

impl Docs {
    /// What `Nav` shows of the collection page: `(session, db, coll, view)` with view "schema" |
    /// "indexes" | "info" (`None`: not on screen; the state is dropped, as 0.6.0 unmounted the panel).
    /// Each view is its own pane: showing another view (or collection) starts it afresh and loads only
    /// what it shows.
    pub fn show_admin(self: &Arc<Self>, target: Option<(String, String, String, &'static str)>) {
        let Some((s, d, c, view)) = target else {
            *lock(&self.admin) = None;
            return;
        };
        let search = view == "indexes" && lock(&self.want_admin_tab).take().as_deref() == Some("search");
        let same = lock(&self.admin).as_ref().is_some_and(|st| st.session == s && st.db == d && st.coll == c && st.view == view);
        if !same {
            return self.open_view(&s, &d, &c, view, if search { "search" } else { view });
        }
        if search {
            self.b.with_ui(|ui| {
                let g = ui.global::<AdminUi>();
                if g.get_atlas() {
                    g.set_tab("search".into());
                }
            });
        }
    }

    /// Starts the `view` pane of `db.coll` on `tab` (the view, or "search" = Indexes on its Search
    /// indexes tab, kept only on Atlas) and loads its data.
    fn open_view(self: &Arc<Self>, session: &str, db: &str, coll: &str, view: &'static str, tab: &str) {
        *lock(&self.admin) = Some(AdminState {
            session: session.into(),
            db: db.into(),
            coll: coll.into(),
            view,
            seq: PANE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1,
            rows: Vec::new(),
            can_hide: true,
            fields: vec![(String::new(), false)],
            search: Vec::new(),
            search_editing: None,
            validator_stored: None,
            validator: None,
        });
        self.b.with_ui(|ui| {
            let g = ui.global::<AdminUi>();
            g.set_ns(format!("{db}.{coll}").into());
            g.set_tab(tab.into());
            g.set_loading(false);
            g.set_error(Msg::default());
            g.set_create_open(false);
            g.set_create_error(Msg::default());
            g.set_search_editor_open(false);
            g.set_search_loaded(false);
            g.set_validator_open(false);
            g.set_violators("".into());
            g.set_pending_hide("".into());
            g.set_drop_advice("".into());
            g.set_sampled(-1);
            g.set_index_rows(ModelRc::default());
            g.set_search_rows(ModelRc::default());
            g.set_schema_rows(ModelRc::default());
            g.set_storage(ModelRc::default());
            g.set_index_sizes(ModelRc::default());
            g.set_options(ModelRc::default());
            g.set_validator_json("".into());
            g.set_raw_options("".into());
            self.push_fields(ui);
        });
        match view {
            "indexes" => {
                self.refresh_indexes();
                self.detect_atlas(session);
            }
            "schema" => self.load_schema(),
            _ => self.load_info(),
        }
    }

    /// Shows the Search tab when the session is Atlas (URI, remembered answer, or `atlas_version`).
    fn detect_atlas(self: &Arc<Self>, session: &str) {
        let uri = self.sessions.session_info(session).map(|i| i.uri);
        let known = lumio_domain::atlas::is_atlas_uri(uri.as_deref()) || lock(&self.atlas).get(session) == Some(&true);
        let cached = lock(&self.atlas).get(session).copied();
        match (known, cached) {
            (true, _) => self.set_atlas(true),
            (false, Some(atlas)) => self.set_atlas(atlas),
            (false, None) => {
                self.set_atlas(false);
                let (core, s) = (self.b.core.clone(), session.to_string());
                let me = self.clone();
                let seq = self.pane_seq();
                self.b.run(async move { search_index::atlas_version(s.clone(), core.state::<AppState>()).await.map(|v| (s, v.is_some())) }, move |_, res| {
                    // A failed probe is transient: not remembered.
                    let Ok((s, atlas)) = res else { return };
                    lock(&me.atlas).insert(s, atlas);
                    if me.is_current(seq) {
                        me.set_atlas(atlas);
                    }
                });
            }
        }
    }

    fn set_atlas(self: &Arc<Self>, atlas: bool) {
        self.b.with_ui(|ui| {
            let g = ui.global::<AdminUi>();
            g.set_atlas(atlas);
            if !atlas && g.get_tab() == "search" {
                g.set_tab("indexes".into());
            }
        });
        if atlas {
            self.load_search();
        }
    }

    pub(super) fn wire_admin(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<AdminUi>();
        let me = self.clone();
        g.on_refresh(move || me.refresh_indexes());
        let me = self.clone();
        g.on_field_edited(move |i, t| {
            if let Some(f) = lock(&me.admin).as_mut().and_then(|s| s.fields.get_mut(i.max(0) as usize)) {
                f.0 = t.to_string();
            }
        });
        let me = self.clone();
        g.on_dir_changed(move |i, desc| {
            if let Some(f) = lock(&me.admin).as_mut().and_then(|s| s.fields.get_mut(i.max(0) as usize)) {
                f.1 = desc;
            }
        });
        let me = self.clone();
        g.on_add_field(move || {
            if let Some(s) = lock(&me.admin).as_mut() {
                s.fields.push((String::new(), false));
            }
            me.b.with_ui(|ui| me.push_fields(ui));
        });
        let me = self.clone();
        g.on_remove_field(move |i| {
            if let Some(s) = lock(&me.admin).as_mut().filter(|s| s.fields.len() > 1) {
                let i = i.max(0) as usize;
                if i < s.fields.len() {
                    s.fields.remove(i);
                }
            }
            me.b.with_ui(|ui| me.push_fields(ui));
        });
        let me = self.clone();
        g.on_create(move || me.create_index());
        let me = self.clone();
        g.on_drop(move |i| me.request_drop(i.max(0) as usize));
        let me = self.clone();
        g.on_drop_anyway(move || {
            let name = me.b.ui.upgrade().map(|ui| ui.global::<AdminUi>().get_drop_advice().to_string()).unwrap_or_default();
            me.b.with_ui(|ui| ui.global::<AdminUi>().set_drop_advice("".into()));
            me.drop_index(name);
        });
        let me = self.clone();
        g.on_hide_instead(move || {
            let name = me.b.ui.upgrade().map(|ui| ui.global::<AdminUi>().get_drop_advice().to_string()).unwrap_or_default();
            me.b.with_ui(|ui| ui.global::<AdminUi>().set_drop_advice("".into()));
            if !name.is_empty() {
                me.set_hidden(name, true);
            }
        });
        let me = self.clone();
        g.on_hide(move |i| me.hide_index(i.max(0) as usize));
        let me = self.clone();
        g.on_confirm_hide(move || {
            let Some(ui) = me.b.ui.upgrade() else { return };
            let name = ui.global::<AdminUi>().get_pending_hide().to_string();
            ui.global::<AdminUi>().set_pending_hide("".into());
            me.set_hidden(name, true);
        });
        let me = self.clone();
        g.on_search_new(move || me.search_new());
        let me = self.clone();
        g.on_search_template_changed(move |i| {
            let Some(t) = search_templates().into_iter().nth(i.max(0) as usize) else { return };
            me.b.with_ui(|ui| {
                let g = ui.global::<AdminUi>();
                g.set_search_definition(t.definition.into());
                g.set_search_type(i32::from(t.ty == SearchIndexType::VectorSearch));
            });
        });
        let me = self.clone();
        g.on_search_edit(move |i| me.search_edit(i.max(0) as usize));
        let me = self.clone();
        g.on_search_save(move || me.search_save());
        let me = self.clone();
        g.on_search_drop(move |i| me.search_drop(i.max(0) as usize));
        let me = self.clone();
        g.on_resample(move || me.load_schema());
        let me = self.clone();
        g.on_edit_validator(move || {
            let error = {
                let mut st = lock(&me.admin);
                let Some(st) = st.as_mut() else { return };
                let m = ValidatorModel::load(st.validator_stored.as_deref());
                let error = m.load_error.as_ref().map(|e| msg("validator_editor_load_error", &[e]));
                st.validator = Some(m);
                error
            };
            me.b.with_ui(|ui| {
                let g = ui.global::<AdminUi>();
                g.set_validator_error(error.unwrap_or_default());
                g.set_violators("".into());
                g.set_validator_tab("tree".into());
                g.set_validator_open(true);
                me.push_validator(ui, true);
            });
        });
        let me = self.clone();
        g.on_validator_json_edited(move |t| me.validator_json_edited(&t));
        let me = self.clone();
        g.on_v_select(move |i| {
            me.validator_edit(true, |m| {
                let rows = lumio_domain::json_schema_model::flatten_tree(&m.root);
                m.selected = usize::try_from(i).ok().and_then(|i| rows.get(i)).map(|r| r.path.clone()).unwrap_or_default();
                false
            });
        });
        let me = self.clone();
        g.on_v_add_field(move || {
            let name = me.b.ui.upgrade().map(|ui| ui.global::<AdminUi>().get_v_new_field().to_string()).unwrap_or_default();
            if me.validator_edit(false, |m| m.add_field(&name)) {
                me.b.with_ui(|ui| ui.global::<AdminUi>().set_v_new_field("".into()));
            }
        });
        let me = self.clone();
        g.on_v_rename(move || {
            let name = me.b.ui.upgrade().map(|ui| ui.global::<AdminUi>().get_v_name().to_string()).unwrap_or_default();
            me.validator_edit(true, |m| m.rename_selected(&name));
        });
        let me = self.clone();
        g.on_v_set_required(move |on| {
            me.validator_edit(false, |m| m.set_selected_required(on));
        });
        let me = self.clone();
        g.on_v_type(move |i, on| {
            let Some(t) = lumio_domain::json_schema_model::BSON_TYPES.get(i.max(0) as usize) else { return };
            me.validator_edit(false, |m| m.toggle_type(t, on));
        });
        let me = self.clone();
        g.on_v_number(move |field, value| {
            me.validator_edit(false, |m| m.set_number(&field, &value));
        });
        let me = self.clone();
        g.on_v_text(move |field, value| {
            me.validator_edit(false, |m| m.set_text(&field, &value));
        });
        let me = self.clone();
        g.on_v_enum_edited(move |value| {
            let mut ok = true;
            me.validator_edit(false, |m| {
                ok = m.set_enum(&value);
                ok
            });
            me.b.with_ui(|ui| ui.global::<AdminUi>().set_v_enum_error(!ok));
        });
        let me = self.clone();
        g.on_v_add_items(move || {
            me.validator_edit(false, ValidatorModel::add_items);
        });
        let me = self.clone();
        g.on_v_remove(move || {
            me.validator_edit(true, ValidatorModel::remove_selected);
        });
        let me = self.clone();
        g.on_open_violators(move || me.open_violators());
        let me = self.clone();
        g.on_validator_from_sample(move || me.validator_from_sample());
        let me = self.clone();
        g.on_validator_test(move || me.validator_test());
        let me = self.clone();
        g.on_validator_save(move || me.validator_save());
        let me = self.clone();
        g.on_close(move || {
            if let Some(nav) = me.nav() {
                nav.show_collection_view(crate::controllers::nav::CollectionView::Data);
            }
        });
    }

    /// The shown pane's load token.
    pub(super) fn pane_seq(&self) -> Option<u64> {
        lock(&self.admin).as_ref().map(|s| s.seq)
    }

    /// A result loaded for pane `seq` still belongs to the pane on screen.
    fn is_current(&self, seq: Option<u64>) -> bool {
        seq.is_some() && self.pane_seq() == seq
    }

    fn target(&self) -> Option<(String, String, String)> {
        lock(&self.admin).as_ref().map(|s| (s.session.clone(), s.db.clone(), s.coll.clone()))
    }

    fn admin_error(&self, ui: &AppWindow, m: Msg) {
        ui.global::<AdminUi>().set_error(m);
    }

    // ---- indexes ---------------------------------------------------------------------------

    fn refresh_indexes(self: &Arc<Self>) {
        let Some((s, d, c)) = self.target() else { return };
        let seq = self.pane_seq();
        self.b.with_ui(|ui| ui.global::<AdminUi>().set_loading(true));
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run(
            async move {
                let st = || core.state::<AppState>();
                let (list, usage, cs, hello) = tokio::join!(
                    index::list_indexes(s.clone(), d.clone(), c.clone(), st()),
                    index::index_stats(s.clone(), d.clone(), c.clone(), st()),
                    stats::coll_stats(s.clone(), d.clone(), c.clone(), st()),
                    server::is_master(s.clone(), st()),
                );
                let traits = parse_server_traits(hello.as_deref().ok());
                let shard = if traits.topology == Some(Topology::Sharded) {
                    let id = serde_json::to_string(&format!("{d}.{c}")).unwrap_or_default();
                    let doc = query::find_by_id(s, "config".into(), "collections".into(), id, core.clone(), st()).await.ok().flatten();
                    parse_shard_key(doc.as_deref())
                } else {
                    None
                };
                (list, usage, cs, traits, shard)
            },
            move |ui, (list, usage, cs, traits, shard)| {
                if !me.is_current(seq) {
                    return;
                }
                let g = ui.global::<AdminUi>();
                g.set_loading(false);
                let infos = match list.map_err(|e| error_msg(&e)).and_then(|l| parse_index_list(&l).map_err(|e| raw(e.to_string()))) {
                    Ok(i) => i,
                    Err(m) => return me.admin_error(ui, m),
                };
                let usage = usage.ok().and_then(|u| parse_index_stats(&u).ok());
                let sizes: HashMap<String, f64> = cs
                    .ok()
                    .and_then(|t| parse_coll_stats(&t).ok())
                    .map(|c| c.index_sizes.into_iter().filter_map(|i| i.bytes.map(|b| (i.name, b))).collect())
                    .unwrap_or_default();
                let now = now_ms();
                let rows = build_index_rows(&infos, usage.as_deref().unwrap_or(&[]), &sizes, now, shard.as_deref());
                let summary = unused_summary(&rows);
                g.set_usage_denied(usage.is_none());
                g.set_unused_count(summary.count as i32);
                g.set_unused_size(format_bytes(Some(summary.bytes)).into());
                let since = usage.as_ref().and_then(|u| u.iter().map(|x| x.since).fold(None, |a: Option<f64>, b| Some(a.map_or(b, |a| a.max(b)))));
                g.set_since(since.filter(|s| *s > 0.0).and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64)).map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default().into());
                let days = usage.as_ref().and_then(|u| data_days(u, now));
                g.set_low_days(days.filter(|d| *d < u64::from(LOW_CONFIDENCE_DAYS)).map_or(-1, |d| d as i32));
                g.set_replica_host(if traits.topology == Some(Topology::Replica) { traits.host.clone().unwrap_or_default() } else { String::new() }.into());
                g.set_sharded(traits.topology == Some(Topology::Sharded));
                g.set_error(Msg::default());
                if let Some(st) = lock(&me.admin).as_mut() {
                    st.rows = rows;
                    st.can_hide = traits.can_hide;
                }
                me.push_index_rows(ui, usage.is_none());
            },
        );
    }

    fn push_index_rows(&self, ui: &AppWindow, denied: bool) {
        let st = lock(&self.admin);
        let Some(s) = st.as_ref() else { return };
        let max = s.rows.iter().filter_map(|r| r.size).fold(0.0_f64, f64::max);
        let rows: Vec<IndexRowData> = s
            .rows
            .iter()
            .map(|r| {
                let i = &r.info;
                let mut flags = Vec::new();
                if i.unique {
                    flags.push("unique".to_string());
                }
                if i.sparse {
                    flags.push("sparse".to_string());
                }
                if i.partial {
                    flags.push("partial".to_string());
                }
                if let Some(t) = i.ttl {
                    flags.push(format!("ttl={t}s"));
                }
                IndexRowData {
                    name: i.name.as_str().into(),
                    keys: describe_keys(&i.entries).into(),
                    flags: if flags.is_empty() { "—".to_string() } else { flags.join(", ") }.into(),
                    size: r.size.map_or("—".to_string(), |b| format_bytes(Some(b))).into(),
                    size_ratio: match r.size {
                        Some(b) if max > 0.0 => (b / max).max(0.02) as f32,
                        _ => 0.0,
                    },
                    uses: if denied { "—".to_string() } else { r.usage.as_ref().map_or("—".to_string(), |u| format_count(Some(u.ops))) }.into(),
                    status: status_key(r.status).into(),
                    redundant: r.redundant_with.clone().unwrap_or_default().into(),
                    hidden: i.hidden,
                    can_drop: !i.is_id,
                    can_hide: !protected(r.status) && (i.hidden || s.can_hide),
                    highlight: matches!(r.status, IndexStatus::Unused | IndexStatus::Rare),
                }
            })
            .collect();
        ui.global::<AdminUi>().set_index_rows(ModelRc::new(VecModel::from(rows)));
    }

    fn push_fields(&self, ui: &AppWindow) {
        let st = lock(&self.admin);
        let Some(s) = st.as_ref() else { return };
        let rows: Vec<IndexFieldRow> = s.fields.iter().map(|(f, d)| IndexFieldRow { field: f.as_str().into(), desc: *d }).collect();
        ui.global::<AdminUi>().set_create_fields(ModelRc::new(VecModel::from(rows)));
    }

    fn create_index(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<AdminUi>();
        let Some((s, d, c)) = self.target() else { return };
        let fields: Vec<IndexField> = lock(&self.admin)
            .as_ref()
            .map(|st| st.fields.iter().map(|(f, desc)| IndexField { field: f.clone(), dir: if *desc { -1 } else { 1 } }).collect())
            .unwrap_or_default();
        if let Some(e) = validate_index_fields(&fields) {
            g.set_create_error(msg(e, &[]));
            return;
        }
        let keys = build_index_keys(&fields);
        let opt = |t: slint::SharedString| Some(t.trim().to_string()).filter(|t| !t.is_empty());
        let name = opt(g.get_create_name());
        let partial = opt(g.get_create_partial());
        let collation = opt(g.get_create_collation());
        let ttl = if g.get_create_ttl_on() { Some(g.get_create_ttl().trim().parse::<i64>().unwrap_or(0)) } else { None };
        let (unique, sparse) = (g.get_create_unique(), g.get_create_sparse());
        g.set_busy(true);
        g.set_create_error(Msg::default());
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run_busy(
            "common_running",
            async move { index::create_index(s, d, c, keys, unique, name, sparse, ttl, partial, collation, core.state::<AppState>()).await },
            move |ui, res| {
                let g = ui.global::<AdminUi>();
                g.set_busy(false);
                match res {
                    Ok(()) => {
                        g.set_create_open(false);
                        if let Some(s) = lock(&me.admin).as_mut() {
                            s.fields = vec![(String::new(), false)];
                        }
                        me.push_fields(ui);
                        me.refresh_indexes();
                    }
                    Err(e) => g.set_create_error(error_msg(&e)),
                }
            },
        );
    }

    /// Drop: a hideable index (visible, unprotected, server ≥ 4.4) first gets the "hide instead?"
    /// advice; otherwise the typed confirmation.
    fn request_drop(self: &Arc<Self>, i: usize) {
        let Some((name, hideable)) = lock(&self.admin)
            .as_ref()
            .and_then(|st| st.rows.get(i).map(|r| (r.info.name.clone(), st.can_hide && !r.info.hidden && !protected(r.status))))
        else {
            return;
        };
        if hideable {
            self.b.with_ui(|ui| ui.global::<AdminUi>().set_drop_advice(name.into()));
        } else {
            self.drop_index(name);
        }
    }

    fn drop_index(self: &Arc<Self>, name: String) {
        let Some((s, d, c)) = self.target() else { return };
        if name.is_empty() {
            return;
        }
        let target = DestructiveTarget { db: d.clone(), coll: Some(c.clone()), index: Some(name.clone()), ..Default::default() };
        let mut req = Request::new(DestructiveOp::DropIndex, target, self.env_of(&s));
        req.detail = format!("{name} · {d}.{c}");
        let me = self.clone();
        self.gate.request(
            req,
            Box::new(move |_| {
                let core = me.b.core.clone();
                let me2 = me.clone();
                me.b.run_busy("common_running", async move { index::drop_index(s, d, c, name, core.state::<AppState>()).await }, move |ui, res| match res {
                    Ok(()) => me2.refresh_indexes(),
                    Err(e) => me2.admin_error(ui, error_msg(&e)),
                });
            }),
        );
    }

    fn hide_index(self: &Arc<Self>, i: usize) {
        let Some((name, hidden)) = lock(&self.admin).as_ref().and_then(|st| st.rows.get(i)).map(|r| (r.info.name.clone(), r.info.hidden)) else { return };
        if hidden {
            self.set_hidden(name, false);
        } else {
            self.b.with_ui(|ui| ui.global::<AdminUi>().set_pending_hide(name.into()));
        }
    }

    fn set_hidden(self: &Arc<Self>, name: String, hidden: bool) {
        let Some((s, d, c)) = self.target() else { return };
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run_busy("common_running", async move { index::set_index_hidden(s, d, c, name, hidden, core.state::<AppState>()).await }, move |ui, res| match res {
            Ok(()) => me.refresh_indexes(),
            Err(e) => me.admin_error(ui, error_msg(&e)),
        });
    }

    // ---- search indexes ----------------------------------------------------------------------

    fn load_search(self: &Arc<Self>) {
        let Some((s, d, c)) = self.target() else { return };
        let seq = self.pane_seq();
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run(async move { search_index::list_search_indexes(s, d, c, core.state::<AppState>()).await }, move |ui, res| {
            if !me.is_current(seq) {
                return;
            }
            let g = ui.global::<AdminUi>();
            g.set_search_loaded(true);
            match res {
                Ok(raw_rows) => {
                    let rows = parse_search_index_list(&raw_rows);
                    g.set_search_unsupported(false);
                    if let Some(st) = lock(&me.admin).as_mut() {
                        st.search = rows;
                    }
                }
                Err(e) => {
                    let text = crate::msg::raw_error_text(&e);
                    if lumio_domain::atlas::is_search_unsupported(&text) {
                        g.set_search_unsupported(true);
                    } else {
                        me.admin_error(ui, error_msg(&e));
                    }
                }
            }
            me.push_search(ui);
        });
    }

    fn push_search(&self, ui: &AppWindow) {
        let st = lock(&self.admin);
        let Some(s) = st.as_ref() else { return };
        let rows: Vec<SearchRowData> = s
            .search
            .iter()
            .map(|r| SearchRowData {
                name: r.name.as_str().into(),
                vector: r.ty == "vectorSearch",
                status: r.status.as_str().into(),
                queryable: r.queryable,
                definition: r.definition.split_whitespace().collect::<Vec<_>>().join(" ").into(),
            })
            .collect();
        ui.global::<AdminUi>().set_search_rows(ModelRc::new(VecModel::from(rows)));
    }

    fn search_new(&self) {
        if let Some(s) = lock(&self.admin).as_mut() {
            s.search_editing = None;
        }
        let t = search_templates().into_iter().next();
        self.b.with_ui(|ui| {
            let g = ui.global::<AdminUi>();
            g.set_search_edit_mode(false);
            g.set_search_name("".into());
            g.set_search_template(0);
            g.set_search_type(0);
            g.set_search_definition(t.map(|t| t.definition).unwrap_or_default().into());
            g.set_search_problem(Msg::default());
            g.set_search_editor_open(true);
        });
    }

    fn search_edit(&self, i: usize) {
        let row = lock(&self.admin).as_ref().and_then(|s| s.search.get(i).cloned());
        let Some(row) = row else { return };
        if let Some(s) = lock(&self.admin).as_mut() {
            s.search_editing = Some(row.name.clone());
        }
        self.b.with_ui(|ui| {
            let g = ui.global::<AdminUi>();
            g.set_search_edit_mode(true);
            g.set_search_name(row.name.into());
            g.set_search_type(i32::from(row.ty == "vectorSearch"));
            g.set_search_definition(row.definition.into());
            g.set_search_problem(Msg::default());
            g.set_search_editor_open(true);
        });
    }

    fn search_save(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<AdminUi>();
        let Some((s, d, c)) = self.target() else { return };
        let ty = if g.get_search_type() == 1 { SearchIndexType::VectorSearch } else { SearchIndexType::Search };
        let text = g.get_search_definition().to_string();
        if let Some(p) = validate_search_definition(&text, ty) {
            g.set_search_problem(msg(problem_key(p), &[]));
            return;
        }
        g.set_search_problem(Msg::default());
        let def = serde_json::from_str::<serde_json::Value>(&text).map(|v| v.to_string()).unwrap_or(text);
        let editing = lock(&self.admin).as_ref().and_then(|st| st.search_editing.clone());
        let name = editing.clone().or_else(|| Some(g.get_search_name().trim().to_string()).filter(|n| !n.is_empty()));
        let target = DestructiveTarget { db: d.clone(), coll: Some(c.clone()), index: name.clone(), ..Default::default() };
        let req = Request::new(DestructiveOp::SearchIndexWrite, target, self.env_of(&s));
        let me = self.clone();
        self.gate.request(
            req,
            Box::new(move |ui| {
                ui.global::<AdminUi>().set_busy(true);
                let core = me.b.core.clone();
                let me2 = me.clone();
                me.b.run(
                    async move {
                        let st = core.state::<AppState>();
                        match editing {
                            Some(n) => search_index::update_search_index(s, d, c, n, def, st).await,
                            None => {
                                let t = if ty == SearchIndexType::VectorSearch { "vectorSearch" } else { "search" };
                                search_index::create_search_index(s, d, c, name, Some(t.into()), def, st).await.map(|_| ())
                            }
                        }
                    },
                    move |ui, res| {
                        let g = ui.global::<AdminUi>();
                        g.set_busy(false);
                        match res {
                            Ok(()) => {
                                g.set_search_editor_open(false);
                                me2.load_search();
                            }
                            Err(e) => g.set_search_problem(error_msg(&e)),
                        }
                    },
                );
            }),
        );
    }

    fn search_drop(self: &Arc<Self>, i: usize) {
        let Some((s, d, c)) = self.target() else { return };
        let Some(name) = lock(&self.admin).as_ref().and_then(|st| st.search.get(i)).map(|r| r.name.clone()) else { return };
        let target = DestructiveTarget { db: d.clone(), coll: Some(c.clone()), index: Some(name.clone()), ..Default::default() };
        let req = Request::new(DestructiveOp::DropIndex, target, self.env_of(&s));
        let me = self.clone();
        self.gate.request(
            req,
            Box::new(move |_| {
                let core = me.b.core.clone();
                let me2 = me.clone();
                me.b.run(async move { search_index::drop_search_index(s, d, c, name, core.state::<AppState>()).await }, move |ui, res| match res {
                    Ok(()) => me2.load_search(),
                    Err(e) => me2.admin_error(ui, error_msg(&e)),
                });
            }),
        );
    }

    // ---- schema --------------------------------------------------------------------------------

    fn load_schema(self: &Arc<Self>) {
        let Some((s, d, c)) = self.target() else { return };
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<AdminUi>();
        // Floor; 0 / NaN become 1.
        let size = g.get_sample_size().trim().parse::<f64>().ok().filter(|n| n.is_finite()).map_or(1, |n| (n.floor() as i64).max(1));
        g.set_sample_size(size.to_string().into());
        g.set_loading(true);
        let seq = self.pane_seq();
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run_busy(
            "common_running",
            async move {
                let raw = query::sample_documents(s, d, c, Some("{}".into()), size, Some(SAMPLE_TIMEOUT_MS), core.clone(), core.state::<AppState>()).await?;
                let docs: Vec<Doc> = raw.iter().filter_map(|r| serde_json::from_str(r.get()).ok()).collect();
                Ok::<_, lumio_core::error::AppError>(infer_schema(&docs))
            },
            move |ui, res| me.schema_loaded(ui, seq, res),
        );
    }

    /// The sample of pane `seq` arrived (dropped when another pane shows now).
    pub(super) fn schema_loaded(&self, ui: &AppWindow, seq: Option<u64>, res: Result<lumio_domain::schema::CollectionSchema, lumio_core::error::AppError>) {
        if !self.is_current(seq) {
            return;
        }
        let g = ui.global::<AdminUi>();
        g.set_loading(false);
        match res {
            Ok(schema) => {
                g.set_sampled(schema.sample_size as i32);
                let rows: Vec<SchemaRowData> = schema
                    .fields
                    .iter()
                    .map(|f| SchemaRowData { path: f.path.as_str().into(), r#type: f.ty.as_str().into(), presence: format_percent(Some(f.presence)).into(), mixed: f.mixed })
                    .collect();
                g.set_schema_rows(ModelRc::new(VecModel::from(rows)));
            }
            Err(e) => self.admin_error(ui, error_msg(&e)),
        }
    }

    // ---- info + validator ---------------------------------------------------------------------

    fn load_info(self: &Arc<Self>) {
        let Some((s, d, c)) = self.target() else { return };
        let seq = self.pane_seq();
        self.b.with_ui(|ui| ui.global::<AdminUi>().set_loading(true));
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run(
            async move {
                let st = || core.state::<AppState>();
                tokio::join!(stats::coll_stats(s.clone(), d.clone(), c.clone(), st()), stats::coll_options(s, d, c, st()))
            },
            move |ui, (cs, co)| {
                if !me.is_current(seq) {
                    return;
                }
                let g = ui.global::<AdminUi>();
                g.set_loading(false);
                match cs.map_err(|e| error_msg(&e)).and_then(|t| parse_coll_stats(&t).map_err(|e| raw(e.to_string()))) {
                    Ok(i) => {
                        let yes_no = |b: bool| if b { "yes" } else { "no" }.to_string();
                        g.set_storage(ModelRc::new(VecModel::from(vec![
                            info("collection_info_namespace", i.ns.clone()),
                            info("collection_info_documents", format_count(i.count)),
                            info("collection_info_data_size", format_bytes(i.size)),
                            info("collection_info_avg_obj_size", format_bytes(i.avg_obj_size)),
                            info("collection_info_storage_size", format_bytes(i.storage_size)),
                            info("collection_info_total_index_size", format_bytes(i.total_index_size)),
                            info("collection_info_indexes", format_count(i.nindexes)),
                            info("collection_info_capped", yes_no(i.capped)),
                        ])));
                        g.set_index_sizes(ModelRc::new(VecModel::from(
                            i.index_sizes.iter().map(|x| InfoRow { label: raw(x.name.clone()), value: format_bytes(x.bytes).into() }).collect::<Vec<_>>(),
                        )));
                    }
                    Err(m) => me.admin_error(ui, m),
                }
                match co.map_err(|e| error_msg(&e)).and_then(|t| parse_coll_options(&t).map_err(|e| raw(e.to_string()))) {
                    Ok(o) => {
                        let dash = |v: &Option<String>| v.clone().unwrap_or_else(|| "—".into());
                        let mut rows = vec![
                            info("collection_info_validation_level", dash(&o.validation_level)),
                            info("collection_info_validation_action", dash(&o.validation_action)),
                            info("collection_info_capped", if o.capped { "yes" } else { "no" }.into()),
                        ];
                        if o.capped {
                            rows.push(info("collection_info_capped_size", format_bytes(o.size)));
                            rows.push(info("collection_info_max_documents", format_count(o.max)));
                        }
                        g.set_options(ModelRc::new(VecModel::from(rows)));
                        g.set_validator_json(o.validator_json.as_deref().map(pretty).unwrap_or_default().into());
                        g.set_raw_options(if o.raw_json == "{}" { String::new() } else { pretty(&o.raw_json) }.into());
                        g.set_validator_level(match o.validation_level.as_deref() {
                            Some("off") => 0,
                            Some("moderate") => 1,
                            _ => 2,
                        });
                        g.set_validator_action(i32::from(o.validation_action.as_deref() == Some("warn")));
                        if let Some(st) = lock(&me.admin).as_mut() {
                            st.validator_stored = o.validator_json;
                        }
                    }
                    Err(m) => me.admin_error(ui, m),
                }
            },
        );
    }

    /// Pushes the open validator editor: tree rows, flags and the JSON text; with `props`, also the
    /// property fields of the selected node (not after a property edit: they are two-way bound and
    /// would fight the typing).
    fn push_validator(&self, ui: &AppWindow, props: bool) {
        use lumio_domain::json_schema_model::{flatten_tree, BSON_TYPES, ITEMS};
        let st = lock(&self.admin);
        let Some(m) = st.as_ref().and_then(|s| s.validator.as_ref()) else { return };
        let g = ui.global::<AdminUi>();
        let flat = flatten_tree(&m.root);
        let selected = flat.iter().position(|r| r.path == m.selected).map_or(-1, |i| i as i32);
        let rows: Vec<SchemaTreeRow> = flat
            .iter()
            .map(|r| SchemaTreeRow { name: r.name.as_str().into(), types: r.node.bson_type.join(" | ").into(), required: r.required, depth: r.depth as i32, items: r.name == ITEMS })
            .collect();
        g.set_v_rows(ModelRc::new(VecModel::from(rows)));
        g.set_v_selected(selected);
        g.set_v_locked(m.locked);
        g.set_v_blocked(m.load_error.is_some());
        if g.get_validator_text() != m.json_text.as_str() {
            g.set_validator_text(m.json_text.as_str().into());
        }
        let node = m.selected_node();
        let leaf = if m.selected_is_items() { "" } else { m.selected.last().map_or("", String::as_str) };
        g.set_v_leaf(leaf.into());
        g.set_v_is_items(m.selected_is_items());
        g.set_v_required(m.selected_required());
        g.set_v_types(ModelRc::new(VecModel::from(BSON_TYPES.iter().map(|t| node.bson_type.iter().any(|x| x == t)).collect::<Vec<_>>())));
        g.set_v_can_add_items(node.bson_type.iter().any(|t| t == "array") && node.items.is_none());
        g.set_v_extra(node.extra.keys().cloned().collect::<Vec<_>>().join(", ").into());
        if props {
            let num = |v: Option<f64>, key: &str| v.or_else(|| node.extra.get(key).and_then(lumio_domain::extjson::num_from_ext)).map(|n| format!("{n}")).unwrap_or_default();
            g.set_v_name(leaf.into());
            g.set_v_min(num(node.minimum, "minimum").into());
            g.set_v_max(num(node.maximum, "maximum").into());
            g.set_v_minlen(num(node.min_length, "minLength").into());
            g.set_v_maxlen(num(node.max_length, "maxLength").into());
            g.set_v_pattern(node.pattern.clone().unwrap_or_default().into());
            g.set_v_desc(node.description.clone().unwrap_or_default().into());
            g.set_v_enum(node.enum_.as_ref().map(|e| serde_json::Value::Array(e.clone()).to_string()).unwrap_or_default().into());
            g.set_v_enum_error(false);
        }
    }

    /// Applies `f` to the open validator editor (`props`: also re-push the property fields); a
    /// change clears the last test result. Returns whether the validator changed.
    fn validator_edit(&self, props: bool, f: impl FnOnce(&mut ValidatorModel) -> bool) -> bool {
        let changed = {
            let mut st = lock(&self.admin);
            let Some(m) = st.as_mut().and_then(|s| s.validator.as_mut()) else { return false };
            f(m)
        };
        self.b.with_ui(|ui| {
            if changed {
                ui.global::<AdminUi>().set_violators("".into());
            }
            self.push_validator(ui, props);
        });
        changed
    }

    fn json_problem(p: &JsonProblem) -> Msg {
        match p {
            JsonProblem::Parse(e) => msg("validator_editor_json_error", &[e]),
            JsonProblem::NotObject => msg("err_filter_not_object", &[]),
        }
    }

    /// The JSON text was typed: a valid object replaces the tree, anything else is reported.
    fn validator_json_edited(&self, text: &str) {
        let problem = {
            let mut st = lock(&self.admin);
            let Some(m) = st.as_mut().and_then(|s| s.validator.as_mut()) else { return };
            m.set_json_text(text);
            m.json_error.as_ref().map(Self::json_problem)
        };
        self.b.with_ui(|ui| {
            let g = ui.global::<AdminUi>();
            g.set_validator_error(problem.clone().unwrap_or_default());
            if problem.is_none() {
                g.set_violators("".into());
                self.push_validator(ui, true);
            }
        });
    }

    /// The edited validator, after taking the JSON text as shown (tests set it directly); `None`
    /// reports why under the editor.
    fn validator_value(&self, ui: &AppWindow) -> Option<serde_json::Value> {
        let g = ui.global::<AdminUi>();
        let text = g.get_validator_text().to_string();
        let mut st = lock(&self.admin);
        let m = st.as_mut()?.validator.get_or_insert_with(|| ValidatorModel::load(None));
        if m.json_text != text {
            m.set_json_text(&text);
        }
        if let Some(p) = &m.json_error {
            g.set_validator_error(Self::json_problem(p));
            return None;
        }
        if let Some(e) = &m.load_error {
            g.set_validator_error(msg("validator_editor_load_error", &[e]));
            return None;
        }
        Some(m.current().clone())
    }

    fn validator_from_sample(self: &Arc<Self>) {
        let Some((s, d, c)) = self.target() else { return };
        if lock(&self.admin).as_ref().and_then(|s| s.validator.as_ref()).is_some_and(|m| m.locked || m.load_error.is_some()) {
            return;
        }
        let core = self.b.core.clone();
        self.b.with_ui(|ui| ui.global::<AdminUi>().set_busy(true));
        let seq = self.pane_seq();
        let me = self.clone();
        self.b.run(
            async move {
                let raw = query::sample_documents(s, d, c, Some("{}".into()), 100, Some(SAMPLE_TIMEOUT_MS), core.clone(), core.state::<AppState>()).await?;
                let docs: Vec<Doc> = raw.iter().filter_map(|r| serde_json::from_str(r.get()).ok()).collect();
                Ok::<_, lumio_core::error::AppError>(docs)
            },
            move |ui, res| {
                let g = ui.global::<AdminUi>();
                g.set_busy(false);
                if !me.is_current(seq) {
                    return;
                }
                match res {
                    Ok(docs) => {
                        let node = lumio_domain::json_schema_model::from_sampled_schema(&infer_schema(&docs), 0.99);
                        g.set_validator_error(Msg::default());
                        me.validator_edit(true, |m| {
                            m.selected.clear();
                            m.edit(|_| node)
                        });
                    }
                    Err(e) => g.set_validator_error(error_msg(&e)),
                }
            },
        );
    }

    fn validator_test(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let Some(v) = self.validator_value(&ui) else { return };
        let Some((s, d, c)) = self.target() else { return };
        let filter = lumio_domain::json_schema_model::violators_filter(&v).to_string();
        let g = ui.global::<AdminUi>();
        g.set_busy(true);
        g.set_violators("".into());
        let core = self.b.core.clone();
        let seq = self.pane_seq();
        let me = self.clone();
        self.b.run(async move { query::count_documents(s, d, c, Some(filter), Some(SAMPLE_TIMEOUT_MS), core.state::<AppState>()).await }, move |ui, res| {
            let g = ui.global::<AdminUi>();
            g.set_busy(false);
            if !me.is_current(seq) {
                return;
            }
            match res {
                Ok(n) => {
                    g.set_violators(n.to_string().into());
                    g.set_violators_one(n == 1);
                }
                Err(e) => g.set_validator_error(error_msg(&e)),
            }
        });
    }

    /// "Open first 20 violators": a Query tab with the `find` of the documents that break the
    /// validator (the work tab covers the pane, whose state is dropped).
    fn open_violators(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        if self.validator_value(&ui).is_none() {
            return;
        }
        let Some((s, d, c)) = self.target() else { return };
        let Some(stmt) = lock(&self.admin).as_ref().and_then(|st| st.validator.as_ref()).map(|m| m.violators_statement(&c)) else { return };
        if !self.open_query(&s, &d, &stmt) {
            return;
        }
        *lock(&self.admin) = None;
    }

    fn validator_save(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let Some(v) = self.validator_value(&ui) else { return };
        let Some((s, d, c)) = self.target() else { return };
        let g = ui.global::<AdminUi>();
        // An unchanged validator is sent byte-identical (only the level / action changed).
        let json = lock(&self.admin).as_ref().and_then(|st| st.validator.as_ref()).and_then(ValidatorModel::save_json).unwrap_or_else(|| v.to_string());
        let level = ["off", "moderate", "strict"].get(g.get_validator_level().max(0) as usize).copied().unwrap_or("strict").to_string();
        let action = if g.get_validator_action() == 1 { "warn" } else { "error" }.to_string();
        let target = DestructiveTarget { db: d.clone(), coll: Some(c.clone()), ..Default::default() };
        let mut req = Request::new(DestructiveOp::SetValidator, target, self.env_of(&s));
        req.undoable = true;
        let me = self.clone();
        self.gate.request(
            req,
            Box::new(move |ui| {
                ui.global::<AdminUi>().set_busy(true);
                let core = me.b.core.clone();
                let me2 = me.clone();
                me.b.run(async move { admin::set_collection_validator(s, d, c, json, level, action, core.state::<AppState>()).await }, move |ui, res| {
                    let g = ui.global::<AdminUi>();
                    g.set_busy(false);
                    match res {
                        Ok(()) => {
                            g.set_validator_open(false);
                            me2.load_info();
                        }
                        Err(e) => g.set_validator_error(error_msg(&e)),
                    }
                });
            }),
        );
    }
}
