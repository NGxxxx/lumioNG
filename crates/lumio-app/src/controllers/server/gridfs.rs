//! GridFS bucket tab (port of `gridfsFiles.svelte.ts`, `GridFsFilesPanel.svelte`,
//! `GridFsPreviewPanel.svelte`, `gridfsDownload.svelte.ts`): the `<bucket>.files` collection paged
//! (50 per page, newest first) and searched by filename; preview of images and text up to 5 MB;
//! download streamed by the core to a typed path, with progress and cancel.
//! No upload / delete (none in 0.6.0 or the core).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use lumio_core::services::gridfs::{gridfs_download, gridfs_preview_bytes, GridfsDownloadProgress};
use lumio_core::services::{import_export, query};
use lumio_core::state::AppState;
use lumio_core::Sink;
use lumio_domain::docid::id_json;
use lumio_domain::gridfs_files::{escape_regex_literal, to_gridfs_file_row, GridfsFileRow};
use lumio_domain::gridfs_preview::{base64_to_utf8_text, classify_preview_kind, PreviewKind, GRIDFS_PREVIEW_CAP_BYTES};
use lumio_domain::stats::format_bytes;
use slint::{ComponentHandle, ModelRc, VecModel};

use super::host::row;
use crate::bridge::{lock, Bridge};
use crate::controllers::toasts;
use crate::msg::{error_msg, msg, raw};
use crate::{AppWindow, GridfsUi, Msg, ToastLevel};

pub const PAGE_SIZE: i64 = 50;
const SORT_BY_UPLOAD_DATE_DESC: &str = r#"{"uploadDate":-1}"#;
/// Legacy `SEARCH_DEBOUNCE_MS`.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Bucket {
    pub session: String,
    pub db: String,
    pub bucket: String,
}

/// The `queryPage` / `countDocuments` filter of a search term.
pub fn filter_json(search: &str) -> String {
    let term = search.trim();
    if term.is_empty() {
        return "{}".into();
    }
    serde_json::json!({ "filename": { "$regex": escape_regex_literal(term), "$options": "i" } }).to_string()
}

pub fn page_count(total: u64) -> i64 {
    ((total as i64 + PAGE_SIZE - 1) / PAGE_SIZE).max(1)
}

/// `Date.toLocaleString()` stand-in: local `YYYY-MM-DD HH:MM:SS`.
fn local_date(iso: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(iso)
        .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|_| iso.to_string())
}

/// Where a download goes by default: the OS download folder (else home) + the file name.
pub fn default_download_path(filename: &str) -> String {
    let dir = dirs::download_dir().or_else(dirs::home_dir).unwrap_or_default();
    let name = if filename.is_empty() { "download" } else { filename };
    // The name comes from the database: keep only its last path component.
    let name = std::path::Path::new(name).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "download".into());
    dir.join(name).to_string_lossy().into_owned()
}

#[derive(Default)]
struct Tab {
    rows: Vec<GridfsFileRow>,
    search: String,
    page: i64,
    total: u64,
    loading: bool,
    error: Option<Msg>,
    generation: u64,
}

#[derive(Default)]
struct Download {
    target: Option<(Bucket, GridfsFileRow)>,
    active: bool,
    done: u64,
    total: Option<u64>,
}

#[derive(Default)]
struct State {
    tabs: HashMap<Bucket, Tab>,
    shown: Option<Bucket>,
    preview: Option<(Bucket, GridfsFileRow)>,
    download: Download,
}

pub struct Gridfs {
    b: Bridge,
    jobs: Arc<super::jobs::Jobs>,
    st: Mutex<State>,
}

impl Gridfs {
    pub fn new(b: Bridge, jobs: Arc<super::jobs::Jobs>) -> Arc<Gridfs> {
        Arc::new(Gridfs { b, jobs, st: Mutex::new(State::default()) })
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<GridfsUi>();
        // Debounced search (timers stay on the UI thread).
        let timer = Rc::new(slint::Timer::default());
        let me = self.clone();
        g.on_search_changed(move |q| {
            let q = q.to_string();
            let me = me.clone();
            timer.start(slint::TimerMode::SingleShot, SEARCH_DEBOUNCE, move || me.set_search(q.clone()));
        });
        let me = self.clone();
        g.on_prev_page(move || me.go(-1));
        let me = self.clone();
        g.on_next_page(move || me.go(1));
        let me = self.clone();
        g.on_row_action(move |r, k| me.row_action(r.max(0) as usize, k));
        let me = self.clone();
        g.on_close_preview(move || {
            lock(&me.st).preview = None;
            me.b.with_ui(|ui| ui.global::<GridfsUi>().set_preview_open(false));
        });
        let me = self.clone();
        g.on_download_previewed(move || {
            let p = lock(&me.st).preview.take();
            me.b.with_ui(|ui| ui.global::<GridfsUi>().set_preview_open(false));
            if let Some((b, r)) = p {
                me.ask_download(b, r);
            }
        });
        let me = self.clone();
        g.on_close_download(move || {
            let mut st = lock(&me.st);
            if !st.download.active {
                st.download.target = None;
            }
            drop(st);
            me.b.with_ui(|ui| ui.global::<GridfsUi>().set_download_open(false));
        });
        let me = self.clone();
        g.on_start_download(move || me.start_download());
        let me = self.clone();
        g.on_cancel_download(move || me.cancel_download());
    }

    pub fn open(self: &Arc<Self>, b: Bucket) {
        let created = {
            let mut st = lock(&self.st);
            if st.tabs.contains_key(&b) {
                false
            } else {
                st.tabs.insert(b.clone(), Tab { page: 1, ..Default::default() });
                true
            }
        };
        if created {
            self.load(b);
        }
    }

    /// Forgets every bucket of a closed session.
    pub fn close_session(&self, session: &str) {
        let mut st = lock(&self.st);
        st.tabs.retain(|b, _| b.session != session);
        if st.shown.as_ref().is_some_and(|b| b.session == session) {
            st.shown = None;
        }
    }

    pub fn show(&self, b: Option<Bucket>) {
        lock(&self.st).shown = b;
    }

    fn set_search(self: &Arc<Self>, q: String) {
        let b = {
            let mut st = lock(&self.st);
            let Some(b) = st.shown.clone() else { return };
            let Some(t) = st.tabs.get_mut(&b) else { return };
            t.search = q;
            t.page = 1;
            b
        };
        self.load(b);
    }

    fn go(self: &Arc<Self>, delta: i64) {
        let b = {
            let mut st = lock(&self.st);
            let Some(b) = st.shown.clone() else { return };
            let Some(t) = st.tabs.get_mut(&b) else { return };
            let next = (t.page + delta).clamp(1, page_count(t.total));
            if next == t.page {
                return;
            }
            t.page = next;
            b
        };
        self.load(b);
    }

    fn load(self: &Arc<Self>, b: Bucket) {
        let (generation, filter, skip) = {
            let mut st = lock(&self.st);
            let Some(t) = st.tabs.get_mut(&b) else { return };
            t.generation += 1;
            t.loading = true;
            t.error = None;
            (t.generation, filter_json(&t.search), (t.page - 1) * PAGE_SIZE)
        };
        self.b.with_ui(|ui| self.push(ui));
        let (core, me, key) = (self.b.core.clone(), self.clone(), b.clone());
        self.b.run(
            async move {
                let coll = format!("{}.files", b.bucket);
                let state = core.state::<AppState>();
                let page = query::query_page(
                    b.session.clone(),
                    b.db.clone(),
                    coll.clone(),
                    skip,
                    PAGE_SIZE,
                    Some(filter.clone()),
                    Some(SORT_BY_UPLOAD_DATE_DESC.into()),
                    None,
                    None,
                    core.clone(),
                    state.clone(),
                );
                let count = query::count_documents(b.session.clone(), b.db.clone(), coll, Some(filter), None, state.clone());
                let (page, count) = tokio::join!(page, count);
                let rows: Vec<GridfsFileRow> = page
                    .map_err(|e| error_msg(&e))?
                    .iter()
                    .filter_map(|r| serde_json::from_str::<lumio_domain::doc::Doc>(r.get()).ok())
                    .map(to_gridfs_file_row)
                    .collect();
                Ok::<_, Msg>((rows, count.map_err(|e| error_msg(&e))?))
            },
            move |ui, res| {
                {
                    let mut st = lock(&me.st);
                    let Some(t) = st.tabs.get_mut(&key) else { return };
                    if t.generation != generation {
                        return;
                    }
                    t.loading = false;
                    match res {
                        Ok((rows, total)) => {
                            t.rows = rows;
                            t.total = total;
                        }
                        Err(m) => {
                            t.rows.clear();
                            t.error = Some(m);
                        }
                    }
                }
                me.push(ui);
            },
        );
    }

    fn row_action(self: &Arc<Self>, r: usize, k: i32) {
        let target = {
            let st = lock(&self.st);
            st.shown.clone().and_then(|b| st.tabs.get(&b).and_then(|t| t.rows.get(r).cloned()).map(|row| (b, row)))
        };
        let Some((b, row)) = target else { return };
        if k == 0 {
            self.preview(b, row);
        } else {
            self.ask_download(b, row);
        }
    }

    fn preview(self: &Arc<Self>, b: Bucket, row: GridfsFileRow) {
        let kind = classify_preview_kind(row.filename.as_deref(), row.content_type.as_deref());
        let over_cap = row.length.is_some_and(|l| l > GRIDFS_PREVIEW_CAP_BYTES as f64);
        let shown_kind = match kind {
            _ if over_cap => "cap",
            PreviewKind::Image => "image",
            PreviewKind::Text => "text",
            // Ruling: no PDF renderer in Slint — offered as a download.
            PreviewKind::Pdf | PreviewKind::Unknown => "unsupported",
        };
        let fetch = matches!(shown_kind, "image" | "text");
        let name = row.filename.clone().unwrap_or_default();
        let id = id_json(&row.doc);
        lock(&self.st).preview = Some((b.clone(), row));
        self.b.with_ui(|ui| {
            let g = ui.global::<GridfsUi>();
            g.set_preview_name(name.into());
            g.set_preview_kind(shown_kind.into());
            g.set_preview_loading(fetch);
            g.set_preview_error(Msg::default());
            g.set_preview_text("".into());
            g.set_preview_image(slint::Image::default());
            g.set_preview_open(true);
        });
        if !fetch {
            return;
        }
        let Some(id) = id else { return };
        let (core, me) = (self.b.core.clone(), self.clone());
        let image = shown_kind == "image";
        self.b.run(
            async move {
                let b64 = gridfs_preview_bytes(b.session, b.db, b.bucket, id, core.state::<AppState>()).await.map_err(|e| error_msg(&e))?;
                if image {
                    // Slint decodes images from files: write the bytes to a temp file.
                    let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).map_err(|e| raw(e.to_string()))?;
                    let path = std::env::temp_dir().join(format!("lumio-gridfs-preview-{}", std::process::id()));
                    std::fs::write(&path, bytes).map_err(|e| raw(e.to_string()))?;
                    Ok(Err(path))
                } else {
                    Ok(Ok(base64_to_utf8_text(&b64).unwrap_or_default()))
                }
            },
            move |ui, res: Result<Result<String, std::path::PathBuf>, Msg>| {
                if lock(&me.st).preview.is_none() {
                    return; // closed meanwhile
                }
                let g = ui.global::<GridfsUi>();
                g.set_preview_loading(false);
                match res {
                    Ok(Ok(text)) => g.set_preview_text(text.into()),
                    Ok(Err(path)) => match slint::Image::load_from_path(&path) {
                        Ok(img) => g.set_preview_image(img),
                        Err(_) => g.set_preview_kind("unsupported".into()),
                    },
                    Err(m) => g.set_preview_error(m),
                }
            },
        );
    }

    fn ask_download(&self, b: Bucket, row: GridfsFileRow) {
        let name = row.filename.clone().unwrap_or_default();
        {
            let mut st = lock(&self.st);
            if st.download.active {
                return; // one download at a time (the core's job slot is per session)
            }
            st.download.target = Some((b, row));
        }
        self.b.with_ui(|ui| {
            let g = ui.global::<GridfsUi>();
            g.set_download_name(name.as_str().into());
            g.set_download_path(default_download_path(&name).into());
            g.set_download_open(true);
        });
    }

    fn start_download(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<GridfsUi>();
        let path = g.get_download_path().trim().to_string();
        if path.is_empty() {
            return;
        }
        let target = {
            let mut st = lock(&self.st);
            if st.download.active {
                return;
            }
            let Some(t) = st.download.target.clone() else { return };
            st.download.active = true;
            st.download.done = 0;
            st.download.total = t.1.length.map(|l| l as u64);
            t
        };
        g.set_download_open(false);
        self.push(&ui);
        let (b, row) = target;
        let Some(id) = id_json(&row.doc) else { return };
        let total = row.length.map_or(0, |l| l as u64);
        // Listed in the status bar's background tasks (the tab may be closed meanwhile).
        let canceller = self.clone();
        let job = self.jobs.register(row.filename.clone().unwrap_or_default(), Some(Box::new(move || canceller.cancel_download())));
        let me = self.clone();
        let progress = Sink::new(move |p: GridfsDownloadProgress| {
            let me = me.clone();
            let _ = me.b.ui.clone().upgrade_in_event_loop(move |ui| {
                lock(&me.st).download.done = p.done;
                let shown = match total {
                    0 => format_bytes(Some(p.done as f64)),
                    t => format!("{} / {}", format_bytes(Some(p.done as f64)), format_bytes(Some(t as f64))),
                };
                me.jobs.progress(job, shown);
                me.push(&ui);
            });
        });
        let (core, me, dest) = (self.b.core.clone(), self.clone(), path.clone());
        self.b.run(
            async move { gridfs_download(b.session, b.db, b.bucket, id, total, dest, progress, core.state::<AppState>()).await },
            move |ui, res| {
                lock(&me.st).download = Download::default();
                me.push(ui);
                let state = match &res {
                    Ok(()) => "done",
                    Err(e) if e.to_string().to_lowercase().contains("cancel") => "cancelled",
                    Err(_) => "failed",
                };
                me.jobs.finish(job, state, false);
                match res {
                    Ok(()) => toasts::push(ui, ToastLevel::Info, msg("gridfs_download_done", &[&path])),
                    Err(e) if e.to_string().to_lowercase().contains("cancel") => toasts::push(ui, ToastLevel::Info, msg("gridfs_download_cancelled", &[])),
                    Err(e) => toasts::push(ui, ToastLevel::Error, msg("gridfs_download_error", &[&crate::msg::raw_error_text(&e)])),
                }
            },
        );
    }

    fn cancel_download(&self) {
        let session = {
            let st = lock(&self.st);
            if !st.download.active {
                return;
            }
            st.download.target.as_ref().map(|(b, _)| b.session.clone())
        };
        let Some(session) = session else { return };
        let core = self.b.core.clone();
        self.b.run(async move { import_export::cancel_export(session, core.state::<AppState>()).await }, |_, _| {});
    }

    /// Pushes the shown bucket and the download state. UI thread only.
    pub fn push(&self, ui: &AppWindow) {
        let st = lock(&self.st);
        let g = ui.global::<GridfsUi>();
        g.set_download_active(st.download.active);
        g.set_download_done(format_bytes(Some(st.download.done as f64)).into());
        g.set_download_total(st.download.total.map(|t| format_bytes(Some(t as f64))).unwrap_or_default().into());
        if let Some((_, r)) = &st.download.target {
            if st.download.active {
                g.set_download_name(r.filename.clone().unwrap_or_default().into());
            }
        }
        let Some(b) = st.shown.as_ref() else { return };
        let Some(t) = st.tabs.get(b) else { return };
        g.set_bucket(format!("{}.{}", b.db, b.bucket).into());
        g.set_count(t.total.min(i32::MAX as u64) as i32);
        g.set_page(t.page as i32);
        g.set_pages(page_count(t.total) as i32);
        g.set_loading(t.loading);
        g.set_error(t.error.clone().unwrap_or_default());
        if g.get_search() != t.search.as_str() && !t.loading {
            g.set_search(t.search.as_str().into());
        }
        let rows: Vec<_> = t
            .rows
            .iter()
            .map(|r| {
                row(
                    vec![
                        r.filename.clone().unwrap_or_default(),
                        format_bytes(r.length),
                        r.content_type.clone().unwrap_or_default(),
                        r.upload_date_iso.as_deref().map(local_date).unwrap_or_default(),
                    ],
                    false,
                    false,
                    true,
                )
            })
            .collect();
        g.set_rows(ModelRc::new(VecModel::from(rows)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_is_a_literal_case_insensitive_filename_regex() {
        assert_eq!(filter_json("  "), "{}");
        let f: serde_json::Value = serde_json::from_str(&filter_json(" a.b ")).unwrap();
        assert_eq!(f["filename"]["$regex"], "a\\.b");
        assert_eq!(f["filename"]["$options"], "i");
    }

    #[test]
    fn pages_round_up_and_never_go_below_one() {
        assert_eq!(page_count(0), 1);
        assert_eq!(page_count(50), 1);
        assert_eq!(page_count(51), 2);
    }

    #[test]
    fn downloads_default_to_the_file_name_in_the_download_folder() {
        let p = default_download_path("../../etc/passwd");
        assert!(p.ends_with("passwd") && !p.contains(".."), "{p}");
        assert!(default_download_path("").ends_with("download"));
    }
}
