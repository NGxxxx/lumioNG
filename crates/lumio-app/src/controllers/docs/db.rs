//! Database screen (ports of `DatabaseCollectionsPanel` + store `databaseCollections`,
//! `DbIndexCheckPanel` + `dbIndexCheck`, `DatabaseDiagram` + `dbDiagram`) and the collection /
//! database dialogs of `NamespacePanel` (`NameDialog`, `NewDatabaseDialog`, drop / truncate through
//! the destructive gate with real counts).
//!
//! Diagram: nodes drag (edges follow), SVG / PNG export (the PNG is the SVG rasterized at 2× with
//! `resvg`), edge decisions persisted per connection + database in prefs `lumio.refEdges.v1`
//! (`ref_edges`; confirming also remembers the reference target in `lumio.refTargets.v1`, removing
//! forgets it), removed edges listed with Restore. "Open filter" opens the target collection's tab
//! filtered to the sampled reference values (through [`Docs::set_on_open_filter`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use lumio_core::services::{admin, connection, index, query, server, stats};
use lumio_core::state::AppState;
use lumio_core::Core;
use lumio_domain::confirm_policy::{DestructiveOp, DestructiveTarget};
use lumio_domain::destructive_counts::{count_from_coll_stats, count_from_db_stats, CountResult};
use lumio_domain::diagram_layout::{build_svg, diagram_bounds, edge_geometry, layout_grid, DiagramEdge, DiagramNode};
use lumio_domain::doc::Doc;
use lumio_domain::index_usage::{build_index_rows, data_days, parse_index_stats, parse_server_traits, parse_shard_key, IndexRow, IndexStatus, Topology, LOW_CONFIDENCE_DAYS};
use lumio_domain::indexes::{describe_keys, parse_index_list};
use lumio_domain::namespaces::{validate_collection_name, validate_database_name};
use lumio_domain::ref_inference::{candidate_refs, collect_ref_values, score_candidate, MIN_REF_SCORE, REF_VALUES_PER_CANDIDATE};
use lumio_domain::schema::infer_schema;
use lumio_domain::selection::id_in_filter;
use lumio_domain::stats::{format_bytes, format_count, parse_coll_stats, parse_db_stats, CollStatsInfo};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use tokio::sync::Semaphore;

use super::gate::{CountKind, Request};
use super::{picker, Ddl, Docs};
use crate::bridge::lock;
use crate::controllers::now_ms;
use crate::controllers::toasts;
use crate::msg::{error_msg, msg};
use crate::{AppWindow, DbCollRow, DbIndexRow, DbUi, DiagramEdgeData, DiagramNodeData, Msg, NameUi, ToastLevel};

/// Legacy `DB_INDEX_CHECK_CONCURRENCY` / diagram concurrency.
const CONCURRENCY: usize = 4;
/// Legacy `DIAGRAM_MAX_COLLECTIONS`.
const DIAGRAM_MAX: usize = 50;
const DIAGRAM_SAMPLE: i64 = 200;
const TIMEOUT_MS: u64 = 15_000;
/// Fields listed in a diagram box before "+N".
const NODE_FIELDS: usize = 6;
/// PNG export scale.
const PNG_SCALE: f32 = 2.0;

fn node_data(n: &DiagramNode) -> DiagramNodeData {
    DiagramNodeData {
        name: n.name.as_str().into(),
        x: n.x as f32,
        y: n.y as f32,
        w: n.w as f32,
        h: n.h as f32,
        fields: ModelRc::new(VecModel::from(n.fields.iter().take(NODE_FIELDS).map(SharedString::from).collect::<Vec<_>>())),
        more: n.fields.len().saturating_sub(NODE_FIELDS) as i32,
    }
}

/// Rasterizes the diagram SVG at 2× (system fonts for the labels) and encodes it as PNG.
pub fn svg_to_png(svg: &str) -> Result<Vec<u8>, String> {
    let mut opt = resvg::usvg::Options::default();
    opt.fontdb_mut().load_system_fonts();
    let tree = resvg::usvg::Tree::from_str(svg, &opt).map_err(|e| e.to_string())?;
    let size = tree.size();
    let (w, h) = ((size.width() * PNG_SCALE).ceil() as u32, (size.height() * PNG_SCALE).ceil() as u32);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w.max(1), h.max(1)).ok_or("empty diagram")?;
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(PNG_SCALE, PNG_SCALE), &mut pixmap.as_mut());
    pixmap.encode_png().map_err(|e| e.to_string())
}

#[derive(Clone)]
enum StatsState {
    Idle,
    Loading,
    Loaded(Box<CollStatsInfo>),
    Error(Msg),
}

#[derive(Clone)]
struct DiagEdge {
    edge: DiagramEdge,
    hits: usize,
    sampled: usize,
    /// The sampled reference values (ExtJSON), for "Open filter".
    sample_ids: Vec<String>,
    removed: bool,
}

#[derive(Default)]
struct Diagram {
    /// The card is open (from its button until Close).
    shown: bool,
    nodes: Vec<DiagramNode>,
    edges: Vec<DiagEdge>,
    selected: Option<usize>,
    done: usize,
    total: usize,
    running: bool,
    finished: bool,
    truncated: bool,
    failed: Vec<String>,
}

#[derive(Default)]
struct IndexCheck {
    /// The card is open (from its button until Close).
    shown: bool,
    rows: Vec<(String, IndexRow)>,
    done: usize,
    total: usize,
    running: bool,
    finished: bool,
    min_days: Option<u64>,
    failed: Vec<String>,
}

pub struct DbState {
    session: String,
    db: String,
    colls: Vec<(String, StatsState, bool)>,
    sort: (String, bool),
    check: Arc<Mutex<IndexCheck>>,
    diagram: Arc<Mutex<Diagram>>,
    /// Bumped by cancel / close: late results of an older run are dropped.
    generation: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
}

/// What the name dialog is for.
#[derive(Debug, Clone)]
pub enum NameTarget {
    NewCollection { session: String, db: String },
    Rename { session: String, db: String, coll: String },
    Duplicate { session: String, db: String, coll: String },
    NewDatabase { session: String },
}

/// Sorts collection rows like the legacy panel: by name (case-insensitive) or a number, rows
/// without stats last in both directions.
fn sort_rows(rows: &mut [(String, StatsState, bool)], col: &str, asc: bool) {
    let key = |s: &StatsState| -> Option<f64> {
        let StatsState::Loaded(i) = s else { return None };
        match col {
            "count" => i.count,
            "avg" => i.avg_obj_size,
            "storage" => i.storage_size,
            "indexes" => i.nindexes,
            "indexSize" => i.total_index_size,
            _ => None,
        }
    };
    rows.sort_by(|a, b| {
        if col == "name" {
            let o = lumio_domain::namespaces::locale_compare(&a.0, &b.0);
            return if asc { o } else { o.reverse() };
        }
        match (key(&a.1), key(&b.1)) {
            (Some(x), Some(y)) => {
                let o = x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal);
                if asc {
                    o
                } else {
                    o.reverse()
                }
            }
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
    });
}

/// Sum of the document counts of `colls` (`None` when any count fails).
async fn count_colls(core: Core, session: String, db: String, colls: Vec<String>) -> Result<CountResult, lumio_core::error::AppError> {
    let mut total = 0.0;
    for c in colls {
        let text = stats::coll_stats(session.clone(), db.clone(), c, core.state::<AppState>()).await?;
        total += count_from_coll_stats(&text).map_err(|_| lumio_core::error::AppError::Query("no count".into()))?.count;
    }
    Ok(CountResult { count: total, bytes: None, collections: None })
}

impl Docs {
    /// What `Nav` shows of the database page (`None`: not on screen; runs stop, the state is dropped).
    pub fn show_database(self: &Arc<Self>, shown: Option<(String, String)>) {
        let Some((s, d)) = shown else {
            self.close_db();
            return;
        };
        let wanted = lock(&self.want_db_tab).take();
        let same = lock(&self.db).as_ref().is_some_and(|st| st.session == s && st.db == d);
        if !same {
            self.open_database(&s, &d);
        }
        // Sidebar "Check indexes" / "Relationship diagram": open that card.
        match wanted.as_deref() {
            Some("indexcheck") => self.check_start(),
            Some("diagram") => self.diag_start(),
            _ => {}
        }
    }

    /// Loads the database page of `db`: collection rows (stats on demand) and the summary.
    pub fn open_database(self: &Arc<Self>, session: &str, db: &str) {
        let colls: Vec<String> = self.sessions.palette_namespaces().into_iter().filter(|(s, _, d, _)| s == session && d == db).map(|(_, _, _, c)| c).collect();
        let mut rows: Vec<(String, StatsState, bool)> = colls.into_iter().map(|c| (c, StatsState::Idle, false)).collect();
        sort_rows(&mut rows, "name", true);
        if let Some(old) = lock(&self.db).take() {
            old.generation.fetch_add(1, Ordering::SeqCst);
            old.cancel.store(true, Ordering::SeqCst);
        }
        *lock(&self.db) = Some(DbState {
            session: session.into(),
            db: db.into(),
            colls: rows,
            sort: ("name".into(), true),
            check: Arc::default(),
            diagram: Arc::default(),
            generation: Arc::default(),
            cancel: Arc::default(),
        });
        self.b.with_ui(|ui| {
            let g = ui.global::<DbUi>();
            g.set_db(db.into());
            g.set_error(Msg::default());
            g.set_bulk_failed("".into());
            g.set_sum_collections("".into());
            self.push_db(ui);
        });
        let (core, me, s, d) = (self.b.core.clone(), self.clone(), session.to_string(), db.to_string());
        let page = lock(&self.db).as_ref().map(|st| st.generation.clone());
        self.b.run(async move { stats::db_stats(s, d, core.state::<AppState>()).await }, move |ui, res| {
            // A late answer for a database page that was replaced meanwhile is dropped.
            let current = lock(&me.db).as_ref().is_some_and(|st| page.as_ref().is_some_and(|p| Arc::ptr_eq(&st.generation, p)));
            if !current {
                return;
            }
            if let Some(i) = res.ok().and_then(|t| parse_db_stats(&t).ok()) {
                let g = ui.global::<DbUi>();
                g.set_sum_collections(format_count(i.collections).into());
                g.set_sum_objects(format_count(i.objects).into());
                g.set_sum_data(format_bytes(i.data_size).into());
                g.set_sum_storage(format_bytes(i.storage_size).into());
            }
        });
    }

    pub(super) fn wire_db(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<DbUi>();
        let me = self.clone();
        g.on_load_stats(move |i| me.load_stats(vec![i.max(0) as usize]));
        let me = self.clone();
        g.on_load_all(move || {
            let idle: Vec<usize> = lock(&me.db).as_ref().map(|s| s.colls.iter().enumerate().filter(|(_, c)| matches!(c.1, StatsState::Idle)).map(|(i, _)| i).collect()).unwrap_or_default();
            me.load_stats(idle);
        });
        let me = self.clone();
        g.on_sort(move |col| {
            if let Some(s) = lock(&me.db).as_mut() {
                let asc = if s.sort.0 == col.as_str() { !s.sort.1 } else { true };
                s.sort = (col.to_string(), asc);
                sort_rows(&mut s.colls, &col, asc);
            }
            me.b.with_ui(|ui| me.push_db(ui));
        });
        let me = self.clone();
        g.on_toggle(move |i| {
            if let Some(c) = lock(&me.db).as_mut().and_then(|s| s.colls.get_mut(i.max(0) as usize)) {
                c.2 = !c.2;
            }
            me.b.with_ui(|ui| me.push_db(ui));
        });
        let me = self.clone();
        g.on_select_all(move |on| {
            if let Some(s) = lock(&me.db).as_mut() {
                s.colls.iter_mut().for_each(|c| c.2 = on);
            }
            me.b.with_ui(|ui| me.push_db(ui));
        });
        let me = self.clone();
        g.on_bulk(move |kind| me.bulk_colls(&kind));
        let me = self.clone();
        g.on_open(move |i| {
            let t = lock(&me.db).as_ref().and_then(|s| s.colls.get(i.max(0) as usize).map(|c| (s.session.clone(), s.db.clone(), c.0.clone())));
            if let Some((s, d, c)) = t {
                me.sessions.open_collection(&s, d, c);
            }
        });
        let me = self.clone();
        g.on_check_start(move || me.check_start());
        let me = self.clone();
        g.on_check_cancel(move || me.cancel_runs());
        let me = self.clone();
        g.on_check_close(move || {
            if let Some(s) = lock(&me.db).as_ref() {
                *lock(&s.check) = IndexCheck::default();
            }
            me.b.with_ui(|ui| me.push_db(ui));
        });
        let me = self.clone();
        g.on_check_open(move |i| {
            let t = lock(&me.db).as_ref().and_then(|s| lock(&s.check).rows.get(i.max(0) as usize).map(|r| (s.session.clone(), s.db.clone(), r.0.clone())));
            if let Some((s, d, c)) = t {
                me.request_admin(&s, &d, &c, "indexes");
            }
        });
        let me = self.clone();
        g.on_diag_start(move || me.diag_start());
        let me = self.clone();
        g.on_diag_cancel(move || me.cancel_runs());
        let me = self.clone();
        g.on_diag_close(move || {
            if let Some(s) = lock(&me.db).as_ref() {
                *lock(&s.diagram) = Diagram::default();
            }
            me.b.with_ui(|ui| me.push_db(ui));
        });
        let me = self.clone();
        g.on_edge_click(move |i| {
            if let Some(s) = lock(&me.db).as_ref() {
                lock(&s.diagram).selected = usize::try_from(i).ok();
            }
            me.b.with_ui(|ui| me.push_diagram(ui));
        });
        let me = self.clone();
        g.on_edge_confirm(move || me.edge_decide(false));
        let me = self.clone();
        g.on_edge_remove(move || me.edge_decide(true));
        let me = self.clone();
        g.on_edge_restore(move |i| me.edge_restore(i.max(0) as usize));
        let me = self.clone();
        g.on_node_moved(move |i, x, y| me.node_moved(i.max(0) as usize, f64::from(x), f64::from(y)));
        let me = self.clone();
        g.on_export_svg(move || me.export_diagram(false));
        let me = self.clone();
        g.on_export_png(move || me.export_diagram(true));
        let me = self.clone();
        g.on_edge_open(move || {
            let t = lock(&me.db).as_ref().and_then(|s| {
                let d = lock(&s.diagram);
                d.selected.and_then(|i| d.edges.iter().filter(|e| !e.removed).nth(i)).map(|e| (s.session.clone(), s.db.clone(), e.edge.to.clone(), id_in_filter(&e.sample_ids)))
            });
            if let Some((s, d, c, filter)) = t {
                me.apply_filter(&s, &d, &c, filter);
            }
        });

        let n = ui.global::<NameUi>();
        let me = self.clone();
        n.on_submit(move || me.name_submit());
        let me = self.clone();
        n.on_cancel(move || {
            *lock(&me.name) = None;
            me.b.with_ui(|ui| ui.global::<NameUi>().set_mode("".into()));
        });
    }

    fn close_db(&self) {
        if let Some(s) = lock(&self.db).take() {
            s.generation.fetch_add(1, Ordering::SeqCst);
            s.cancel.store(true, Ordering::SeqCst);
        }
    }

    fn cancel_runs(&self) {
        if let Some(s) = lock(&self.db).as_ref() {
            s.cancel.store(true, Ordering::SeqCst);
            s.generation.fetch_add(1, Ordering::SeqCst);
            lock(&s.check).running = false;
            lock(&s.diagram).running = false;
        }
        self.b.with_ui(|ui| self.push_db(ui));
    }

    // ---- collections ----------------------------------------------------------------------------

    fn load_stats(self: &Arc<Self>, indices: Vec<usize>) {
        let jobs: Vec<(String, String, String)> = {
            let mut st = lock(&self.db);
            let Some(s) = st.as_mut() else { return };
            let (session, db) = (s.session.clone(), s.db.clone());
            indices
                .into_iter()
                .filter_map(|i| {
                    let c = s.colls.get_mut(i)?;
                    c.1 = StatsState::Loading;
                    Some((session.clone(), db.clone(), c.0.clone()))
                })
                .collect()
        };
        self.b.with_ui(|ui| self.push_db(ui));
        for (s, d, c) in jobs {
            let (core, me, name) = (self.b.core.clone(), self.clone(), c.clone());
            self.b.run(async move { stats::coll_stats(s, d, c, core.state::<AppState>()).await }, move |ui, res| {
                let state = match res.map_err(|e| error_msg(&e)).and_then(|t| parse_coll_stats(&t).map_err(|e| crate::msg::raw(e.to_string()))) {
                    Ok(i) => StatsState::Loaded(Box::new(i)),
                    Err(m) => StatsState::Error(m),
                };
                if let Some(s) = lock(&me.db).as_mut() {
                    if let Some(c) = s.colls.iter_mut().find(|c| c.0 == name) {
                        c.1 = state;
                    }
                    let (col, asc) = s.sort.clone();
                    sort_rows(&mut s.colls, &col, asc);
                }
                me.push_db(ui);
            });
        }
    }

    fn bulk_colls(self: &Arc<Self>, kind: &str) {
        let Some((session, db, colls)) = lock(&self.db).as_ref().map(|s| (s.session.clone(), s.db.clone(), s.colls.iter().filter(|c| c.2).map(|c| c.0.clone()).collect::<Vec<_>>())) else { return };
        if colls.is_empty() {
            return;
        }
        if kind == "export" {
            let pre: Vec<(String, String)> = colls.iter().map(|c| (db.clone(), c.clone())).collect();
            self.close_db();
            self.open_export(&session, &pre);
            return;
        }
        let drop = kind == "drop";
        self.request_drop_or_truncate(session, db, colls, drop);
    }

    /// Drop / truncate one or several collections through the gate (count = sum of their docs).
    pub(super) fn request_drop_or_truncate(self: &Arc<Self>, session: String, db: String, colls: Vec<String>, drop: bool) {
        let op = if drop { DestructiveOp::DropCollection } else { DestructiveOp::Truncate };
        let target = DestructiveTarget { db: db.clone(), coll: (colls.len() == 1).then(|| colls[0].clone()), colls: colls.clone(), ..Default::default() };
        let mut req = Request::new(op, target, self.env_of(&session));
        req.fetch = Some(Box::pin(count_colls(self.b.core.clone(), session.clone(), db.clone(), colls.clone())));
        req.count_kind = if colls.len() > 1 { CountKind::Total } else { CountKind::Coll };
        if colls.len() > 1 {
            req.detail = colls.join(", ");
        }
        let me = self.clone();
        self.gate.request(
            req,
            Box::new(move |_| {
                let core = me.b.core.clone();
                let me2 = me.clone();
                let (s2, d2) = (session.clone(), db.clone());
                let all = colls.clone();
                me.b.run_busy(
                    "common_running",
                    async move {
                        let mut failed = Vec::new();
                        for c in colls {
                            let st = core.state::<AppState>();
                            let r = if drop { admin::drop_collection(s2.clone(), d2.clone(), c.clone(), st).await } else { admin::truncate_collection(s2.clone(), d2.clone(), c.clone(), st).await.map(|_| ()) };
                            if r.is_err() {
                                failed.push(c);
                            }
                        }
                        failed
                    },
                    move |ui, failed| {
                        let dropped: Vec<String> = all.iter().filter(|c| !failed.contains(c)).cloned().collect();
                        me2.sessions.refresh_session(&session);
                        if let Some(s) = lock(&me2.db).as_mut().filter(|s| s.session == session && s.db == db) {
                            if drop {
                                s.colls.retain(|c| failed.contains(&c.0) || !c.2);
                            }
                            for c in s.colls.iter_mut() {
                                c.2 = failed.contains(&c.0);
                                if !drop && !failed.contains(&c.0) {
                                    c.1 = StatsState::Idle;
                                }
                            }
                        }
                        ui.global::<DbUi>().set_bulk_failed(failed.join(", ").into());
                        if !failed.is_empty() {
                            crate::controllers::toasts::push(ui, crate::ToastLevel::Error, msg("db_collections_bulk_failed", &[&failed.join(", ")]));
                        }
                        me2.push_db(ui);
                        me2.changed(ui, &session, &db, "");
                        if drop {
                            for coll in dropped {
                                me2.fire_ddl(Ddl::DroppedCollection { session: session.clone(), db: db.clone(), coll });
                            }
                        }
                    },
                );
            }),
        );
    }

    fn push_db(&self, ui: &AppWindow) {
        let st = lock(&self.db);
        let Some(s) = st.as_ref() else { return };
        let g = ui.global::<DbUi>();
        let rows: Vec<DbCollRow> = s
            .colls
            .iter()
            .map(|(name, state, checked)| {
                let mut r = DbCollRow { name: name.as_str().into(), checked: *checked, ..Default::default() };
                match state {
                    StatsState::Idle => r.state = "idle".into(),
                    StatsState::Loading => r.state = "loading".into(),
                    StatsState::Error(m) => {
                        r.state = "error".into();
                        r.error = m.clone();
                    }
                    StatsState::Loaded(i) => {
                        r.state = "loaded".into();
                        r.docs = format_count(i.count).into();
                        r.avg = format_bytes(i.avg_obj_size).into();
                        r.storage = format_bytes(i.storage_size).into();
                        r.indexes = format_count(i.nindexes).into();
                        r.index_size = format_bytes(i.total_index_size).into();
                    }
                }
                r
            })
            .collect();
        g.set_selected(s.colls.iter().filter(|c| c.2).count() as i32);
        g.set_rows(ModelRc::new(VecModel::from(rows)));
        g.set_sort_col(s.sort.0.as_str().into());
        g.set_sort_asc(s.sort.1);
        let c = lock(&s.check);
        g.set_check_shown(c.shown);
        g.set_check_running(c.running);
        g.set_check_finished(c.finished);
        g.set_check_done(c.done as i32);
        g.set_check_total(c.total as i32);
        g.set_check_low_days(c.min_days.filter(|d| *d < u64::from(LOW_CONFIDENCE_DAYS)).map_or(-1, |d| d as i32));
        g.set_check_failed(c.failed.join(", ").into());
        g.set_check_rows(ModelRc::new(VecModel::from(
            c.rows
                .iter()
                .map(|(coll, r)| DbIndexRow {
                    coll: coll.as_str().into(),
                    name: r.info.name.as_str().into(),
                    keys: describe_keys(&r.info.entries).into(),
                    size: format_bytes(r.size).into(),
                    uses: r.usage.as_ref().map_or("—".into(), |u| format_count(Some(u.ops))).into(),
                    status: if r.status == IndexStatus::Unused { "unused" } else { "rare" }.into(),
                })
                .collect::<Vec<_>>(),
        )));
        drop(c);
        drop(st);
        self.push_diagram(ui);
    }

    // ---- index check -----------------------------------------------------------------------------

    fn check_start(self: &Arc<Self>) {
        let Some((session, db, colls, check, gen, cancel)) = lock(&self.db).as_ref().map(|s| {
            (s.session.clone(), s.db.clone(), s.colls.iter().map(|c| c.0.clone()).filter(|c| !c.starts_with("system.")).collect::<Vec<_>>(), s.check.clone(), s.generation.clone(), s.cancel.clone())
        }) else {
            return;
        };
        // Already running: the card is shown, the run is not restarted.
        {
            let mut k = lock(&check);
            if k.running {
                k.shown = true;
                drop(k);
                return self.b.with_ui(|ui| self.push_db(ui));
            }
        }
        cancel.store(false, Ordering::SeqCst);
        let my = gen.load(Ordering::SeqCst);
        *lock(&check) = IndexCheck { shown: true, total: colls.len(), running: true, ..Default::default() };
        self.b.with_ui(|ui| self.push_db(ui));
        let core = self.b.core.clone();
        let weak = self.b.ui.clone();
        let me = self.clone();
        let me_done = self.clone();
        self.b.run(
            async move {
                let sharded = server::is_master(session.clone(), core.state::<AppState>()).await.ok().map(|h| parse_server_traits(Some(&h)).topology == Some(Topology::Sharded)).unwrap_or(false);
                let sem = Arc::new(Semaphore::new(CONCURRENCY));
                let mut set = tokio::task::JoinSet::new();
                for c in colls {
                    let (core, session, db, sem, check, gen, cancel, weak, me) = (core.clone(), session.clone(), db.clone(), sem.clone(), check.clone(), gen.clone(), cancel.clone(), weak.clone(), me.clone());
                    set.spawn(async move {
                        let _permit = sem.acquire_owned().await;
                        if cancel.load(Ordering::SeqCst) || gen.load(Ordering::SeqCst) != my {
                            return;
                        }
                        let st = || core.state::<AppState>();
                        let (list, usage, cs) = tokio::join!(
                            index::list_indexes(session.clone(), db.clone(), c.clone(), st()),
                            index::index_stats(session.clone(), db.clone(), c.clone(), st()),
                            stats::coll_stats(session.clone(), db.clone(), c.clone(), st()),
                        );
                        let shard = if sharded {
                            let id = serde_json::to_string(&format!("{db}.{c}")).unwrap_or_default();
                            parse_shard_key(query::find_by_id(session, "config".into(), "collections".into(), id, core.clone(), st()).await.ok().flatten().as_deref())
                        } else {
                            None
                        };
                        if gen.load(Ordering::SeqCst) != my {
                            return;
                        }
                        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_millis() as f64);
                        let outcome = (|| {
                            let infos = parse_index_list(&list.ok()?).ok()?;
                            let usage = parse_index_stats(&usage.ok()?).ok()?;
                            let sizes: HashMap<String, f64> = cs.ok().and_then(|t| parse_coll_stats(&t).ok()).map(|i| i.index_sizes.into_iter().filter_map(|s| s.bytes.map(|b| (s.name, b))).collect()).unwrap_or_default();
                            let rows = build_index_rows(&infos, &usage, &sizes, now, shard.as_deref());
                            Some((data_days(&usage, now), rows))
                        })();
                        {
                            let mut k = lock(&check);
                            k.done += 1;
                            match outcome {
                                Some((days, rows)) => {
                                    if let Some(d) = days {
                                        k.min_days = Some(k.min_days.map_or(d, |m| m.min(d)));
                                    }
                                    k.rows.extend(rows.into_iter().filter(|r| matches!(r.status, IndexStatus::Unused | IndexStatus::Rare)).map(|r| (c.clone(), r)));
                                    k.rows.sort_by(|a, b| b.1.size.unwrap_or(0.0).partial_cmp(&a.1.size.unwrap_or(0.0)).unwrap_or(std::cmp::Ordering::Equal));
                                }
                                None => k.failed.push(c.clone()),
                            }
                        }
                        let _ = weak.upgrade_in_event_loop(move |ui| me.push_db(&ui));
                    });
                }
                while set.join_next().await.is_some() {}
                if gen.load(Ordering::SeqCst) == my {
                    let mut k = lock(&check);
                    k.running = false;
                    k.finished = true;
                }
            },
            move |ui, ()| me_done.push_db(ui),
        );
    }

    /// Test hook: one collection's index-check result arrived (rows of `coll`, its days of usage data).
    #[cfg(test)]
    pub(super) fn check_result(&self, coll: &str, rows: Vec<IndexRow>, days: Option<u64>) {
        if let Some(s) = lock(&self.db).as_ref() {
            let mut k = lock(&s.check);
            k.done += 1;
            k.min_days = days.or(k.min_days);
            k.rows.extend(rows.into_iter().map(|r| (coll.to_string(), r)));
        }
        self.b.with_ui(|ui| self.push_db(ui));
    }

    // ---- diagram ---------------------------------------------------------------------------------

    fn diag_start(self: &Arc<Self>) {
        let Some((session, db, diagram, gen, cancel)) = lock(&self.db).as_ref().map(|s| (s.session.clone(), s.db.clone(), s.diagram.clone(), s.generation.clone(), s.cancel.clone())) else { return };
        cancel.store(false, Ordering::SeqCst);
        let my = gen.load(Ordering::SeqCst);
        // The user's decisions: persisted ones (prefs), then this screen's (when prefs are unavailable).
        let mut decisions: HashMap<String, bool> = lock(&diagram).edges.iter().filter(|e| e.removed || e.edge.confirmed).map(|e| (e.edge.id.clone(), e.removed)).collect();
        let conn = self.sessions.session_info(&session).and_then(|i| i.conn_id);
        if let Some(p) = self.prefs.get() {
            for (id, d) in super::ref_edges::decisions(p.get(super::ref_edges::KEY).as_deref(), conn, &db) {
                decisions.insert(id, d == super::ref_edges::Decision::Removed);
            }
        }
        *lock(&diagram) = Diagram { shown: true, running: true, ..Default::default() };
        self.b.with_ui(|ui| self.push_db(ui));
        let core = self.b.core.clone();
        let weak = self.b.ui.clone();
        let me = self.clone();
        let progress = move || {
            let me = me.clone();
            let _ = weak.upgrade_in_event_loop(move |ui| me.push_db(&ui));
        };
        let me = self.clone();
        self.b.run(
            async move {
                let st = || core.state::<AppState>();
                let mut colls = connection::list_plain_collections(session.clone(), db.clone(), st()).await.unwrap_or_default();
                {
                    let mut d = lock(&diagram);
                    d.truncated = colls.len() > DIAGRAM_MAX;
                    colls.truncate(DIAGRAM_MAX);
                    d.total = colls.len();
                }
                let mut samples: HashMap<String, Vec<Doc>> = HashMap::new();
                let mut schemas = Vec::new();
                for chunk in colls.chunks(CONCURRENCY) {
                    if cancel.load(Ordering::SeqCst) || gen.load(Ordering::SeqCst) != my {
                        return;
                    }
                    let mut set = tokio::task::JoinSet::new();
                    for c in chunk {
                        let (core, s, d, c) = (core.clone(), session.clone(), db.clone(), c.clone());
                        set.spawn(async move {
                            let r = query::sample_documents(s, d, c.clone(), Some("{}".into()), DIAGRAM_SAMPLE, Some(TIMEOUT_MS), core.clone(), core.state::<AppState>()).await;
                            (c, r.map(|raw| raw.iter().filter_map(|r| serde_json::from_str::<Doc>(r.get()).ok()).collect::<Vec<_>>()))
                        });
                    }
                    while let Some(Ok((c, r))) = set.join_next().await {
                        let docs = match r {
                            Ok(d) => d,
                            Err(_) => {
                                lock(&diagram).failed.push(c.clone());
                                Vec::new()
                            }
                        };
                        schemas.push((c.clone(), infer_schema(&docs)));
                        samples.insert(c, docs);
                        lock(&diagram).done += 1;
                        progress();
                    }
                }
                schemas.sort_by(|a, b| colls.iter().position(|c| *c == a.0).cmp(&colls.iter().position(|c| *c == b.0)));
                let cands = candidate_refs(&schemas);
                lock(&diagram).total += cands.len();
                let mut edges = Vec::new();
                for cand in cands {
                    if cancel.load(Ordering::SeqCst) || gen.load(Ordering::SeqCst) != my {
                        return;
                    }
                    let values = collect_ref_values(samples.get(&cand.from).map_or(&[][..], |v| v), &cand.path, REF_VALUES_PER_CANDIDATE);
                    if !values.is_empty() {
                        let found = query::query_page(session.clone(), db.clone(), cand.to.clone(), 0, values.len() as i64, Some(id_in_filter(&values)), None, Some("{\"_id\":1}".into()), Some(TIMEOUT_MS), core.clone(), st()).await;
                        match found {
                            Ok(docs) => {
                                let hits = docs.len().min(values.len());
                                let score = score_candidate(hits, values.len());
                                let removed = decisions.get(&cand.id).copied();
                                if score >= MIN_REF_SCORE || removed == Some(false) {
                                    edges.push(DiagEdge {
                                        edge: DiagramEdge { id: cand.id, from: cand.from, path: cand.path, to: cand.to, many: cand.many, score, confirmed: removed == Some(false) },
                                        hits,
                                        sampled: values.len(),
                                        sample_ids: values.clone(),
                                        removed: removed == Some(true),
                                    });
                                }
                            }
                            Err(_) => lock(&diagram).failed.push(cand.to.clone()),
                        }
                    }
                    lock(&diagram).done += 1;
                    progress();
                }
                edges.sort_by(|a, b| b.edge.score.partial_cmp(&a.edge.score).unwrap_or(std::cmp::Ordering::Equal).then(a.edge.id.cmp(&b.edge.id)));
                let visible: Vec<DiagramEdge> = edges.iter().filter(|e| !e.removed).map(|e| e.edge.clone()).collect();
                let mut d = lock(&diagram);
                d.nodes = layout_grid(&colls, &visible);
                for n in d.nodes.iter_mut() {
                    // Field list of each box (top-level fields of the inferred schema).
                    let fields: Vec<String> = schemas.iter().find(|s| s.0 == n.name).map(|s| s.1.fields.iter().filter(|f| !f.path.contains('.')).map(|f| f.path.clone()).collect()).unwrap_or_default();
                    if n.fields.is_empty() {
                        n.fields = fields;
                    }
                }
                d.edges = edges;
                d.running = false;
                d.finished = true;
                d.failed.sort();
                d.failed.dedup();
            },
            move |ui, ()| me.push_db(ui),
        );
    }

    /// Confirm / remove the selected edge: persisted, and the
    /// reference jump's remembered target follows.
    fn edge_decide(&self, remove: bool) {
        let decided = lock(&self.db).as_ref().and_then(|s| {
            let mut d = lock(&s.diagram);
            let visible: Vec<usize> = d.edges.iter().enumerate().filter(|(_, e)| !e.removed).map(|(i, _)| i).collect();
            let &i = d.selected.and_then(|sel| visible.get(sel))?;
            if remove {
                d.edges[i].removed = true;
                d.edges[i].edge.confirmed = false;
                d.selected = None;
            } else {
                d.edges[i].edge.confirmed = true;
            }
            Some((s.session.clone(), s.db.clone(), d.edges[i].edge.clone()))
        });
        if let Some((session, db, e)) = decided {
            self.persist_edge(&session, &db, &e, Some(if remove { super::ref_edges::Decision::Removed } else { super::ref_edges::Decision::Confirmed }));
        }
        self.b.with_ui(|ui| self.push_diagram(ui));
    }

    /// "Restore" removed edge `i` (index into the removed list): back as a guess, decision cleared.
    fn edge_restore(&self, i: usize) {
        let restored = lock(&self.db).as_ref().and_then(|s| {
            let mut d = lock(&s.diagram);
            let &k = d.edges.iter().enumerate().filter(|(_, e)| e.removed).map(|(k, _)| k).collect::<Vec<_>>().get(i)?;
            d.edges[k].removed = false;
            d.edges[k].edge.confirmed = false;
            Some((s.session.clone(), s.db.clone(), d.edges[k].edge.clone()))
        });
        if let Some((session, db, e)) = restored {
            self.persist_edge(&session, &db, &e, None);
        }
        self.b.with_ui(|ui| self.push_diagram(ui));
    }

    fn persist_edge(&self, session: &str, db: &str, e: &DiagramEdge, d: Option<super::ref_edges::Decision>) {
        let Some(p) = self.prefs.get() else { return };
        let conn = self.sessions.session_info(session).and_then(|i| i.conn_id);
        let key = super::ref_edges::edge_key(conn, db, &e.id);
        let stored = p.get(super::ref_edges::KEY);
        let next = match d {
            Some(d) => super::ref_edges::set(stored.as_deref(), &key, d, now_ms()),
            None => super::ref_edges::clear(stored.as_deref(), &key),
        };
        p.set(super::ref_edges::KEY, &next);
        use crate::controllers::ref_memory as rm;
        let mkey = lumio_domain::ref_target::memory_key(conn.map(i64::from), db, &e.from, &e.path);
        let refs = p.get(rm::KEY);
        match d {
            Some(super::ref_edges::Decision::Confirmed) => p.set(rm::KEY, &rm::remember(refs.as_deref(), &mkey, &e.to, now_ms())),
            Some(super::ref_edges::Decision::Removed) if rm::get_remembered(refs.as_deref(), &mkey).as_deref() == Some(e.to.as_str()) => p.set(rm::KEY, &rm::forget(refs.as_deref(), &mkey)),
            _ => {}
        }
    }

    /// Node `i` dragged to `(x, y)` (not above / left of the canvas); the node row is updated in
    /// place (its element keeps the pointer grab) and the edges are redrawn.
    fn node_moved(&self, i: usize, x: f64, y: f64) {
        let row = lock(&self.db).as_ref().and_then(|s| {
            let mut d = lock(&s.diagram);
            let n = d.nodes.get_mut(i)?;
            n.x = x.max(0.0);
            n.y = y.max(0.0);
            Some(node_data(n))
        });
        let Some(row) = row else { return };
        self.b.with_ui(|ui| {
            let g = ui.global::<DbUi>();
            let nodes = g.get_nodes();
            match nodes.as_any().downcast_ref::<VecModel<DiagramNodeData>>() {
                Some(v) if i < v.row_count() => {
                    v.set_row_data(i, row);
                    self.push_edges(ui);
                }
                _ => self.push_diagram(ui),
            }
        });
    }

    /// The diagram as SVG (visible edges), for both exports.
    fn diagram_svg(&self) -> Option<(String, String)> {
        let st = lock(&self.db);
        let s = st.as_ref()?;
        let d = lock(&s.diagram);
        let visible: Vec<DiagramEdge> = d.edges.iter().filter(|e| !e.removed).map(|e| e.edge.clone()).collect();
        Some((s.db.clone(), build_svg(&d.nodes, &visible)))
    }

    /// "Export SVG" / "Export PNG" to `<db>-diagram.svg|png`.
    fn export_diagram(self: &Arc<Self>, png: bool) {
        let Some((db, svg)) = self.diagram_svg() else { return };
        let ext = if png { "png" } else { "svg" };
        let name = format!("{db}-diagram.{ext}");
        self.b.run(
            async move {
                let Some(path) = picker::save_file(name, ext.to_string()).await else { return Ok(false) };
                let bytes = if png { svg_to_png(&svg)? } else { svg.into_bytes() };
                std::fs::write(&path, bytes).map(|()| true).map_err(|e| e.to_string())
            },
            |ui, res: Result<bool, String>| {
                if let Err(e) = res {
                    toasts::push(ui, ToastLevel::Error, msg("dbdiag_export_failed", &[&e]));
                }
            },
        );
    }

    fn push_diagram(&self, ui: &AppWindow) {
        {
            let st = lock(&self.db);
            let Some(s) = st.as_ref() else { return };
            let d = lock(&s.diagram);
            let g = ui.global::<DbUi>();
            g.set_diag_shown(d.shown);
            g.set_diag_running(d.running);
            g.set_diag_finished(d.finished);
            g.set_diag_done(d.done as i32);
            g.set_diag_total(d.total as i32);
            g.set_diag_truncated(d.truncated);
            g.set_diag_failed(d.failed.join(", ").into());
            g.set_nodes(ModelRc::new(VecModel::from(d.nodes.iter().map(node_data).collect::<Vec<_>>())));
            let removed: Vec<SharedString> = d.edges.iter().filter(|e| e.removed).map(|e| format!("{}.{} → {}", e.edge.from, e.edge.path, e.edge.to).into()).collect();
            g.set_removed(ModelRc::new(VecModel::from(removed)));
        }
        self.push_edges(ui);
    }

    /// Canvas size, edge lines and the selected edge's details (after a layout change or a drag).
    fn push_edges(&self, ui: &AppWindow) {
        let st = lock(&self.db);
        let Some(s) = st.as_ref() else { return };
        let d = lock(&s.diagram);
        let g = ui.global::<DbUi>();
        let (w, h) = diagram_bounds(&d.nodes);
        g.set_diag_width(w as f32);
        g.set_diag_height(h as f32);
        let by_name: HashMap<&str, &DiagramNode> = d.nodes.iter().map(|n| (n.name.as_str(), n)).collect();
        let visible: Vec<&DiagEdge> = d.edges.iter().filter(|e| !e.removed).collect();
        let edges: Vec<DiagramEdgeData> = visible
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                let (a, b) = (by_name.get(e.edge.from.as_str())?, by_name.get(e.edge.to.as_str())?);
                let geo = edge_geometry(a, b);
                Some(DiagramEdgeData {
                    d: geo.d.into(),
                    label: format!("{}{}", e.edge.path, if e.edge.many { " [ ]" } else { "" }).into(),
                    mid_x: geo.mid.0 as f32,
                    mid_y: geo.mid.1 as f32,
                    confirmed: e.edge.confirmed,
                    selected: d.selected == Some(i),
                })
            })
            .collect();
        g.set_edges(ModelRc::new(VecModel::from(edges)));
        match d.selected.and_then(|i| visible.get(i)) {
            Some(e) => {
                g.set_edge_selected(d.selected.unwrap_or(0) as i32);
                g.set_edge_from(e.edge.from.as_str().into());
                g.set_edge_path(e.edge.path.as_str().into());
                g.set_edge_to(e.edge.to.as_str().into());
                g.set_edge_many(e.edge.many);
                g.set_edge_confirmed(e.edge.confirmed);
                g.set_edge_percent((e.edge.score * 100.0).round() as i32);
                g.set_edge_hits(e.hits as i32);
                g.set_edge_sampled(e.sampled as i32);
            }
            None => g.set_edge_selected(-1),
        }
    }

    // ---- collection / database dialogs and drops -----------------------------------------------

    /// Opens the name dialog (new collection, rename, duplicate, new database).
    pub fn open_name_dialog(&self, target: NameTarget) {
        let (mode, value2) = match &target {
            NameTarget::NewCollection { .. } => ("new-coll", String::new()),
            NameTarget::Rename { coll, .. } => ("rename", coll.clone()),
            NameTarget::Duplicate { coll, .. } => ("duplicate", format!("{coll}_copy")),
            NameTarget::NewDatabase { .. } => ("new-db", String::new()),
        };
        *lock(&self.name) = Some(target);
        self.b.with_ui(|ui| {
            let n = ui.global::<NameUi>();
            n.set_value("".into());
            n.set_value2(value2.into());
            n.set_error(Msg::default());
            n.set_busy(false);
            n.set_mode(mode.into());
        });
    }

    fn name_submit(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let n = ui.global::<NameUi>();
        if n.get_busy() {
            return;
        }
        let Some(target) = lock(&self.name).clone() else { return };
        let (v1, v2) = (n.get_value().trim().to_string(), n.get_value2().trim().to_string());
        let err = match &target {
            NameTarget::NewDatabase { .. } => validate_database_name(&v1).or_else(|| validate_collection_name(&v2)),
            _ => validate_collection_name(&v2),
        };
        if let Some(e) = err {
            n.set_error(msg(e, &[]));
            return;
        }
        n.set_busy(true);
        n.set_error(Msg::default());
        let core = self.b.core.clone();
        let me = self.clone();
        let session = match &target {
            NameTarget::NewCollection { session, .. } | NameTarget::Rename { session, .. } | NameTarget::Duplicate { session, .. } | NameTarget::NewDatabase { session } => session.clone(),
        };
        let sid = session.clone();
        let renamed = match &target {
            NameTarget::Rename { session, db, coll } => Some(Ddl::Renamed { session: session.clone(), db: db.clone(), old: coll.clone(), new: v2.clone() }),
            _ => None,
        };
        self.b.run(
            async move {
                let st = core.state::<AppState>();
                match target {
                    NameTarget::NewCollection { session, db } => admin::create_collection(session, db, v2, st).await,
                    NameTarget::Rename { session, db, coll } => admin::rename_collection(session, db, coll, v2, st).await,
                    NameTarget::Duplicate { session, db, coll } => admin::duplicate_collection(session, db, coll, v2, st).await,
                    NameTarget::NewDatabase { session } => admin::create_collection(session, v1, v2, st).await,
                }
            },
            move |ui, res| {
                let n = ui.global::<NameUi>();
                n.set_busy(false);
                match res {
                    Ok(()) => {
                        *lock(&me.name) = None;
                        n.set_mode("".into());
                        me.sessions.refresh_session(&sid);
                        if let Some(e) = renamed {
                            me.fire_ddl(e);
                        }
                    }
                    Err(e) => n.set_error(error_msg(&e)),
                }
            },
        );
    }

    /// Drop a whole database through the gate (count from `dbStats`).
    pub fn request_drop_database(self: &Arc<Self>, session: &str, db: &str) {
        let (core, s, d) = (self.b.core.clone(), session.to_string(), db.to_string());
        let mut req = Request::new(DestructiveOp::DropDatabase, DestructiveTarget { db: db.into(), ..Default::default() }, self.env_of(session));
        req.fetch = Some(Box::pin(async move {
            let text = stats::db_stats(s, d, core.state::<AppState>()).await?;
            count_from_db_stats(&text).map_err(|_| lumio_core::error::AppError::Query("no count".into()))
        }));
        req.count_kind = CountKind::Db;
        let me = self.clone();
        let (session, db) = (session.to_string(), db.to_string());
        self.gate.request(
            req,
            Box::new(move |_| {
                let core = me.b.core.clone();
                let me2 = me.clone();
                let (s, d) = (session.clone(), db.clone());
                me.b.run_busy("common_running", async move { admin::drop_database(s, d, core.state::<AppState>()).await }, move |ui, res| match res {
                    Ok(()) => {
                        me2.sessions.refresh_session(&session);
                        me2.fire_ddl(Ddl::DroppedDatabase { session: session.clone(), db: db.clone() });
                    }
                    Err(e) => crate::controllers::toasts::push(ui, crate::ToastLevel::Error, error_msg(&e)),
                });
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loaded(count: f64) -> StatsState {
        StatsState::Loaded(Box::new(CollStatsInfo {
            ns: String::new(),
            count: Some(count),
            size: None,
            avg_obj_size: None,
            storage_size: None,
            total_index_size: None,
            nindexes: None,
            index_sizes: Vec::new(),
            capped: false,
        }))
    }

    #[test]
    fn rows_without_stats_sort_last_in_both_directions() {
        let mut rows = vec![("b".to_string(), StatsState::Idle, false), ("a".to_string(), loaded(5.0), false), ("c".to_string(), loaded(9.0), false)];
        sort_rows(&mut rows, "count", true);
        assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["a", "c", "b"]);
        sort_rows(&mut rows, "count", false);
        assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["c", "a", "b"]);
        sort_rows(&mut rows, "name", false);
        assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["c", "b", "a"]);
    }
}
