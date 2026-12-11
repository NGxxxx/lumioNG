//! Debug-only `LUMIO_DEV_OPEN` script: `;`-separated steps that drive the window to a screen
//! (`conn:1;coll:shop.orders/schema;dialog:about`). The parser is pure; [`install`] runs the steps
//! through the same `Nav` methods the UI uses. Debug builds only (the module is not compiled in release).

use std::collections::VecDeque;
use std::sync::Arc;

use lumio_core::services::connection;
use lumio_domain::session::saved_session_id;
use slint::ComponentHandle;

use super::nav::{CollectionView, HostSection};
use super::nav_ctl::Nav;
use super::sessions::Sessions;
use crate::bridge::Bridge;
use crate::{AppWindow, ConnUi, QueryUi, ServerUi, ShellUi};

#[derive(Debug, Clone, PartialEq)]
pub enum DevStep {
    Conn(u32),
    Host(Option<HostSection>),
    Db(String),
    Coll { db: String, coll: String, view: Option<CollectionView> },
    Query(Option<String>),
    /// `watch:` opens the change stream view, `watchq:` the profiler (Queries) view.
    Watch { db: String, coll: Option<String>, queries: bool },
    Compare { db: String, coll: String },
    NewDoc { db: String, coll: String },
    Dialog(String),
    /// `shot:<ms>:<path>`: after `ms`, writes the window (`Window::take_snapshot`) as a PPM and quits.
    Shot { delay_ms: u64, path: String },
    /// `wait:<ms>`: the following steps run after `ms` (a page or a stats load has arrived).
    Wait(u64),
    /// `ui:<name>[:<arg>]`: a screen reached by a UI action (see [`UI_STEPS`]), called as the
    /// button would, never as synthetic input.
    Ui { name: String, arg: Option<String> },
    /// `cmd:<id>`: runs an app command (`ShellUi.run`, as its menu item does), e.g. `file.export`.
    Cmd(String),
    /// `probe:<label>:<ms>`: measures the next `ms` of the UI thread (frames, CPU; `dev_probe`).
    Probe { label: String, ms: u64 },
    /// `rss:<label>`: prints the process's resident and peak memory (`/proc/self/status`).
    Rss(String),
}

/// `ui:` steps: collection view / filter / sort, grid row actions (peek, menu, inline edit), Watch
/// (select / pause a change, start the profiler, select a query), the
/// database page's stats and diagram, the validator editor, the query tab's run / builder (select a stage) / panes.
const UI_STEPS: [&str; 33] = [
    "tree", "filter-json", "quick", "sort", "peek", "peekjson", "menu", "edit", "stats", "diagram", "validator", "run", "builder", "history", "explain", "qlog",
    "settings", "qtree", "open", "dest", "cycle", "cview", "view", "fjson", "ftree", "rows", "showall", "count",
    "wselect", "wtoggle", "qstart", "qselect", "stage",
];

// `close` dismisses the start-up session manager and any modal (screenshots).
const DIALOGS: [&str; 10] = ["about", "shortcuts", "palette", "mcp", "audit", "compat", "sessions", "log", "saved", "close"];

fn name(s: &str, what: &str) -> Result<String, String> {
    if s.is_empty() {
        Err(format!("empty {what}"))
    } else {
        Ok(s.to_string())
    }
}

/// `db.coll`, split on the first dot (database names have none).
fn namespace(s: &str) -> Result<(String, String), String> {
    let (db, coll) = s.split_once('.').ok_or_else(|| format!("expected <db>.<coll>, got `{s}`"))?;
    Ok((name(db, "database")?, name(coll, "collection")?))
}

fn step(raw: &str) -> Result<DevStep, String> {
    let (head, rest) = match raw.split_once(':') {
        Some((h, r)) => (h, Some(r)),
        None => (raw, None),
    };
    if let Some(sec) = head.strip_prefix("host/").filter(|_| rest.is_none()) {
        return HostSection::parse(sec).map(|s| DevStep::Host(Some(s))).ok_or_else(|| format!("unknown host section `{sec}`"));
    }
    match (head, rest) {
        ("host", None) => Ok(DevStep::Host(None)),
        ("conn", Some(id)) => id.parse().map(DevStep::Conn).map_err(|_| format!("bad connection id `{id}`")),
        ("db", Some(db)) => Ok(DevStep::Db(name(db, "database")?)),
        ("coll", Some(r)) => {
            let (ns, view) = match r.rsplit_once('/') {
                Some((ns, v)) => (ns, Some(CollectionView::parse(v).ok_or_else(|| format!("unknown view `{v}`"))?)),
                None => (r, None),
            };
            let (db, coll) = namespace(ns)?;
            Ok(DevStep::Coll { db, coll, view })
        }
        ("query", None) => Ok(DevStep::Query(None)),
        ("query", Some(stmt)) => Ok(DevStep::Query(Some(stmt.to_string()))),
        ("watch" | "watchq", Some(r)) => {
            let queries = head == "watchq";
            match r.split_once('.') {
                Some(_) => namespace(r).map(|(db, c)| DevStep::Watch { db, coll: Some(c), queries }),
                None => Ok(DevStep::Watch { db: name(r, "database")?, coll: None, queries }),
            }
        }
        ("compare", Some(r)) => namespace(r).map(|(db, coll)| DevStep::Compare { db, coll }),
        ("doc", Some(r)) => match r.strip_prefix("new:") {
            Some(ns) => namespace(ns).map(|(db, coll)| DevStep::NewDoc { db, coll }),
            None => Err(format!("unknown step `{raw}`")),
        },
        ("shot", Some(r)) => match r.split_once(':') {
            Some((ms, path)) if !path.is_empty() => {
                ms.parse().map(|delay_ms| DevStep::Shot { delay_ms, path: path.to_string() }).map_err(|_| format!("bad delay `{ms}`"))
            }
            _ => Err(format!("expected shot:<ms>:<path>, got `{raw}`")),
        },
        ("wait", Some(ms)) => ms.parse().map(DevStep::Wait).map_err(|_| format!("bad delay `{ms}`")),
        ("ui", Some(r)) => {
            let (name, arg) = match r.split_once(':') {
                Some((n, a)) => (n, Some(a.to_string())),
                None => (r, None),
            };
            match UI_STEPS.contains(&name) {
                true => Ok(DevStep::Ui { name: name.to_string(), arg }),
                false => Err(format!("unknown ui step `{name}`")),
            }
        }
        ("cmd", Some(id)) => Ok(DevStep::Cmd(name(id, "command")?)),
        ("rss", Some(l)) => Ok(DevStep::Rss(name(l, "label")?)),
        ("probe", Some(r)) => match r.rsplit_once(':') {
            Some((label, ms)) => ms.parse().map(|ms| DevStep::Probe { label: label.to_string(), ms }).map_err(|_| format!("bad window `{ms}`")),
            None => Err(format!("expected probe:<label>:<ms>, got `{raw}`")),
        },
        ("dialog", Some(d)) if DIALOGS.contains(&d) => Ok(DevStep::Dialog(d.to_string())),
        ("dialog", Some(d)) => Err(format!("unknown dialog `{d}`")),
        _ => Err(format!("unknown step `{raw}`")),
    }
}

pub fn parse(spec: &str) -> Result<Vec<DevStep>, String> {
    spec.split(';').map(str::trim).filter(|s| !s.is_empty()).map(step).collect()
}

/// Reads `LUMIO_DEV_OPEN` once and runs it: a `conn:<id>` step connects the saved connection and the
/// steps after it apply once that session is connected.
pub fn install(nav: &Arc<Nav>, sessions: &Arc<Sessions>) {
    let Ok(spec) = std::env::var("LUMIO_DEV_OPEN") else { return };
    match parse(&spec) {
        Ok(steps) => run(nav.clone(), sessions.clone(), steps.into(), None),
        Err(e) => eprintln!("LUMIO_DEV_OPEN: {e}"),
    }
}

fn run(nav: Arc<Nav>, sessions: Arc<Sessions>, mut steps: VecDeque<DevStep>, mut session: Option<String>) {
    while let Some(step) = steps.pop_front() {
        match step {
            DevStep::Conn(id) => return connect(nav, sessions, id, steps),
            DevStep::Wait(ms) => {
                return slint::Timer::single_shot(std::time::Duration::from_millis(ms), move || run(nav, sessions, steps, session));
            }
            step => apply(&nav, sessions.bridge(), session.as_deref(), &step),
        }
        session = session.or_else(|| nav.active_session_id());
    }
}

/// Connects saved connection `id`, then runs the rest.
fn connect(nav: Arc<Nav>, sessions: Arc<Sessions>, id: u32, rest: VecDeque<DevStep>) {
    let b = sessions.bridge().clone();
    let core = b.core.clone();
    b.run(async move { connection::list_connections(core).await }, move |_, res| {
        let saved = res.ok().and_then(|l| l.into_iter().find(|c| c.id == id));
        let Some(req) = saved.and_then(|s| crate::conn_form::saved_request(&s).ok()) else { return eprintln!("LUMIO_DEV_OPEN: no connectable saved connection {id}") };
        let s2 = sessions.clone();
        sessions.focus_or_open(req, move |_, ok| match ok {
            true => run(nav, s2, rest, Some(saved_session_id(id))),
            false => eprintln!("LUMIO_DEV_OPEN: connecting {id} failed"),
        });
    });
}

/// One step on `session` (the connected one); dialogs need no session.
pub fn apply(nav: &Arc<Nav>, b: &Bridge, session: Option<&str>, step: &DevStep) {
    if let DevStep::Dialog(d) = step {
        return b.with_ui(|ui| dialog(ui, d));
    }
    if let DevStep::Cmd(id) = step {
        return b.with_ui(|ui| {
            ui.global::<ShellUi>().invoke_run(id.as_str().into());
        });
    }
    if let DevStep::Rss(label) = step {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let kb: Vec<&str> = status.lines().filter(|l| l.starts_with("VmRSS") || l.starts_with("VmHWM")).collect();
        return eprintln!("RSS {label} {}", kb.join(" ").split_whitespace().collect::<Vec<_>>().join(" "));
    }
    if let DevStep::Probe { label, ms } = step {
        return super::dev_probe::window(label, *ms);
    }
    if let DevStep::Shot { delay_ms, path } = step {
        return shot(b, *delay_ms, path.clone());
    }
    if let DevStep::Ui { name, arg } = step {
        return ui_step(nav, b, name, arg.as_deref().unwrap_or(""));
    }
    let Some(s) = session else { return eprintln!("LUMIO_DEV_OPEN: `{step:?}` needs a connected session") };
    match step {
        DevStep::Host(sec) => {
            nav.select_host(s);
            if let Some(sec) = sec {
                nav.set_host_section(*sec);
            }
        }
        DevStep::Db(db) => nav.select_database(s, db),
        DevStep::Coll { db, coll, view: None } => nav.select_collection(s, db, coll),
        DevStep::Coll { db, coll, view: Some(v) } => nav.select_collection_view(s, db, coll, *v),
        DevStep::Query(stmt) => {
            let stmt = stmt.clone().unwrap_or_else(|| lumio_domain::query_statement::aggregate_template(""));
            nav.open_query(Some(s), None, &stmt, None);
        }
        DevStep::Watch { db, coll, queries } => nav.open_watch(Some(s), Some(db.clone()), coll.clone(), None, if *queries { "queries" } else { "changes" }),
        DevStep::Compare { db, coll } => nav.open_compare(Some(s), db, coll),
        DevStep::NewDoc { db, coll } => {
            nav.open_document(Some(s), db, coll, crate::controllers::nav::DocMode::Insert, None);
        }
        DevStep::Conn(_) | DevStep::Dialog(_) | DevStep::Shot { .. } | DevStep::Wait(_) | DevStep::Ui { .. } | DevStep::Cmd(_) | DevStep::Probe { .. } | DevStep::Rss(_) => {}
    }
}

/// Screenshots without the desktop (the screen may be off): the window as a binary PPM, then quit.
fn shot(b: &Bridge, delay_ms: u64, path: String) {
    let b = b.clone();
    slint::Timer::single_shot(std::time::Duration::from_millis(delay_ms), move || {
        b.with_ui(|ui| match ui.window().take_snapshot() {
            Ok(px) => {
                let mut out = format!("P6\n{} {}\n255\n", px.width(), px.height()).into_bytes();
                out.extend(px.as_slice().iter().flat_map(|p| [p.r, p.g, p.b]));
                if let Err(e) = std::fs::write(&path, out) {
                    eprintln!("LUMIO_DEV_OPEN: writing {path}: {e}");
                }
            }
            Err(e) => eprintln!("LUMIO_DEV_OPEN: snapshot: {e}"),
        });
        let _ = slint::quit_event_loop();
    });
}

/// `<row>:<path>` of the grid steps (row 0 when absent).
fn row_path(arg: &str) -> (usize, String) {
    let (r, p) = arg.split_once(':').unwrap_or((arg, ""));
    (r.parse().unwrap_or(0), p.to_string())
}

fn ui_step(nav: &Arc<Nav>, b: &Bridge, name: &str, arg: &str) {
    use crate::controllers::grid_bridge::View;
    use lumio_grid::GridAction;
    let grid = |a: GridAction| {
        if let Some(t) = nav.dev_tabs() {
            if let Some(id) = t.shown_id() {
                t.grid_action(id, View::Table, a);
            }
        }
    };
    let (row, path) = row_path(arg);
    match name {
        "peek" => grid(GridAction::Peek { row, edit: false }),
        "menu" => grid(GridAction::ContextMenu { row, path: Some(path).filter(|p| !p.is_empty()), x: 520.0, y: 300.0 }),
        "edit" => grid(GridAction::EditCell { row, path }),
        "open" => {
            if let Some(t) = nav.dev_tabs() {
                if let Some(id) = t.shown_id() {
                    t.dev_open_document(id, row);
                }
            }
        }
        "dest" => nav.show_destination(),
        "cycle" => nav.cycle_work(1),
        _ => b.with_ui(|ui| {
            let (c, q) = (ui.global::<crate::CollUi>(), ui.global::<QueryUi>());
            match name {
                "tree" => c.invoke_set_view(1),
                "filter-json" => c.invoke_set_filter_mode(1),
                "peekjson" => c.invoke_peek_action("tab-json".into()),
                "quick" => c.invoke_quick_accepted(arg.into()),
                "sort" => c.invoke_sort_op("add".into(), arg.into()),
                "stats" => ui.global::<crate::DbUi>().invoke_load_all(),
                "diagram" => ui.global::<crate::DbUi>().invoke_diag_start(),
                "validator" => ui.global::<crate::AdminUi>().invoke_edit_validator(),
                "run" => q.invoke_run(),
                "explain" => q.invoke_explain(),
                "builder" => q.invoke_set_mode("builder".into()),
                "stage" => q.invoke_stage_select(arg.parse().unwrap_or(0)),
                "history" => q.invoke_command("history".into()),
                "qlog" => q.invoke_set_bottom("log".into()),
                "settings" => q.set_settings_open(true),
                "qtree" => q.invoke_set_view("tree".into()),
                "cview" => ui.global::<crate::NavUi>().invoke_set_collection_view(arg.into()),
                "view" => c.invoke_set_view(arg.parse().unwrap_or(0)),
                "fjson" => ui.global::<crate::DocFormUi>().invoke_show_json(),
                "ftree" => ui.global::<crate::DocFormUi>().invoke_show_tree(),
                "rows" => c.invoke_set_page_size(arg.parse().unwrap_or(50)),
                "showall" => c.invoke_show_all(arg == "confirmed"),
                "wselect" => ui.global::<crate::WatchUi>().invoke_select(arg.parse().unwrap_or(0)),
                "wtoggle" => ui.global::<crate::WatchUi>().invoke_toggle(),
                "qstart" => ui.global::<crate::WatchUi>().invoke_q_start(),
                "qselect" => ui.global::<crate::WatchUi>().invoke_q_select(arg.parse().unwrap_or(0)),
                "count" => {
                    use slint::Model;
                    eprintln!(
                        "DEV count: rows {} total {} all {} page-size {} busy {} loading-all {} read {}",
                        c.get_table_rows().row_count(),
                        c.get_total(),
                        c.get_all_shown(),
                        c.get_page_size(),
                        c.get_busy(),
                        c.get_loading_all(),
                        c.get_load_done()
                    );
                }
                _ => {}
            }
        }),
    }
}

fn dialog(ui: &AppWindow, d: &str) {
    let g = ui.global::<ShellUi>();
    match d {
        "about" | "shortcuts" | "audit" => g.set_modal(d.into()),
        "palette" => ui.invoke_open_palette(),
        "log" => g.set_log_open(true),
        "sessions" => ui.global::<ConnUi>().set_manager_open(true),
        "mcp" => ui.global::<ServerUi>().invoke_command("mcp".into()),
        "saved" => g.set_saved_queries_open(true),
        "compat" => ui.global::<QueryUi>().invoke_command(d.into()),
        "close" => {
            ui.global::<ConnUi>().set_manager_open(false);
            g.set_modal("".into());
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> String {
        x.to_string()
    }

    #[test]
    fn parses_every_step_kind() {
        let steps = parse("conn:3; host; host/currentOps; db:shop; coll:shop.orders; coll:shop.orders/schema; query; query:db.a.find(); watch:shop; watch:shop.orders; compare:shop.orders; doc:new:shop.orders; dialog:about").unwrap();
        assert_eq!(
            steps,
            vec![
                DevStep::Conn(3),
                DevStep::Host(None),
                DevStep::Host(Some(HostSection::CurrentOps)),
                DevStep::Db(s("shop")),
                DevStep::Coll { db: s("shop"), coll: s("orders"), view: None },
                DevStep::Coll { db: s("shop"), coll: s("orders"), view: Some(CollectionView::Schema) },
                DevStep::Query(None),
                DevStep::Query(Some(s("db.a.find()"))),
                DevStep::Watch { db: s("shop"), coll: None, queries: false },
                DevStep::Watch { db: s("shop"), coll: Some(s("orders")), queries: false },
                DevStep::Compare { db: s("shop"), coll: s("orders") },
                DevStep::NewDoc { db: s("shop"), coll: s("orders") },
                DevStep::Dialog(s("about")),
            ]
        );
        for d in DIALOGS {
            assert_eq!(parse(&format!("dialog:{d}")).unwrap(), [DevStep::Dialog(d.into())]);
        }
        assert_eq!(parse("").unwrap(), []);
    }

    #[test]
    fn wait_and_ui_steps_reach_screens_without_input() {
        assert_eq!(parse("wait:800; ui:tree; ui:quick:status:paid; ui:menu:2:status").unwrap(), vec![
            DevStep::Wait(800),
            DevStep::Ui { name: s("tree"), arg: None },
            DevStep::Ui { name: s("quick"), arg: Some(s("status:paid")) },
            DevStep::Ui { name: s("menu"), arg: Some(s("2:status")) },
        ]);
        for bad in ["wait", "wait:x", "ui", "ui:", "ui:bogus"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn probe_and_switch_steps_parse() {
        assert_eq!(parse("probe:open doc:1500; ui:open:3; ui:cview:schema; ui:dest; ui:cycle").unwrap(), vec![
            DevStep::Probe { label: s("open doc"), ms: 1500 },
            DevStep::Ui { name: s("open"), arg: Some(s("3")) },
            DevStep::Ui { name: s("cview"), arg: Some(s("schema")) },
            DevStep::Ui { name: s("dest"), arg: None },
            DevStep::Ui { name: s("cycle"), arg: None },
        ]);
        assert_eq!(parse("rss:after open").unwrap(), [DevStep::Rss(s("after open"))]);
        for bad in ["probe", "probe:x", "probe:x:y", "rss", "rss:"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn cmd_steps_run_an_app_command() {
        assert_eq!(parse("cmd:file.export; cmd:help.shortcuts").unwrap(), vec![DevStep::Cmd(s("file.export")), DevStep::Cmd(s("help.shortcuts"))]);
        for bad in ["cmd", "cmd:"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn shot_takes_a_delay_and_a_path() {
        assert_eq!(parse("dialog:about; shot:2500:/tmp/a b.ppm").unwrap()[1], DevStep::Shot { delay_ms: 2500, path: s("/tmp/a b.ppm") });
        for bad in ["shot", "shot:100", "shot:100:", "shot:x:/a.ppm"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn collection_names_with_dots_split_on_the_first_dot() {
        assert_eq!(parse("coll:shop.system.views/data").unwrap(), [DevStep::Coll { db: s("shop"), coll: s("system.views"), view: Some(CollectionView::Data) }]);
        assert_eq!(parse("watch:shop.a.b").unwrap(), [DevStep::Watch { db: s("shop"), coll: Some(s("a.b")), queries: false }]);
        assert_eq!(parse("watchq:shop.orders").unwrap(), [DevStep::Watch { db: s("shop"), coll: Some(s("orders")), queries: true }]);
        assert_eq!(parse("doc:new:d.c.x").unwrap(), [DevStep::NewDoc { db: s("d"), coll: s("c.x") }]);
    }

    #[test]
    fn unknown_steps_are_errors() {
        for bad in ["nope", "conn:x", "conn", "host/bogus", "coll:shop", "coll:shop.orders/bogus", "coll:.orders", "db:", "dialog:bogus", "doc:old:a.b", "compare:shop", "wat:1", "query:a;bogus"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
