//! Paging of a collection tab: page loads (with a race guard), page size, show all.

use std::sync::Arc;

use lumio_core::bson_json::RawDoc;
use lumio_domain::paging::{clamp_page, skip_for, SHOW_ALL_WARN_THRESHOLD};
use slint::ComponentHandle;

use crate::bridge::lock;
use crate::controllers::collection_query::{self as cq, PageRequest};
use crate::controllers::grid_bridge as gb;
use crate::msg::msg;
use crate::{AppWindow, CollUi};
use lumio_core::Sink;

use super::*;

/// What a load of `t` fetches: its current page, or every match once "Show all" is on.
fn page_request(t: &CollView, timeout_ms: u64) -> PageRequest {
    PageRequest {
        session: t.session.clone(),
        db: t.db.clone(),
        coll: t.coll.clone(),
        filter: t.filter.clone(),
        sort: t.sort.clone(),
        hidden: t.saved.hidden.clone(),
        page: t.page,
        page_size: t.page_size,
        all: t.all_shown || t.all_pending,
        total: t.total,
        loaded: t.loaded.clone(),
        timeout_ms,
    }
}

impl CollectionTabs {
    /// The request and generation of the latest load of `id` (tests drive `apply` with them).
    #[cfg(test)]
    pub(crate) fn last_load(&self, id: u64) -> Option<(PageRequest, u64)> {
        let timeout = self.query_timeout_ms();
        lock(&self.st).tab(id).map(|t| (page_request(t, timeout), t.generation))
    }

    fn query_timeout_ms(&self) -> u64 {
        cq::query_timeout_ms(self.prefs.get(cq::QUERY_TIMEOUT_KEY).as_deref())
    }

    /// Loads the tab's current page; `with_count` also recounts (first page, new filter / sort).
    pub(super) fn load(self: &Arc<Self>, id: u64, with_count: bool) {
        self.start_load(id, with_count, false);
    }

    /// Starts a load; `show_all` fetches every match while the pager stays paged until it arrives
    /// (any other load drops a pending Show all).
    fn start_load(self: &Arc<Self>, id: u64, with_count: bool, show_all: bool) {
        let timeout = self.query_timeout_ms();
        let job = {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            t.generation += 1;
            t.loading = true;
            t.load_started = Some(std::time::Instant::now());
            t.all_pending = show_all;
            t.progress = 0;
            t.load_error = None;
            (page_request(t, timeout), t.generation)
        };
        let (req, generation) = job;
        self.b.with_ui(|ui| self.push(ui));
        let core = self.b.core.clone();
        let me = self.clone();
        let progress = {
            let (me, ui) = (self.clone(), self.b.ui.clone());
            Sink::new(move |n: u64| {
                let me = me.clone();
                let _ = ui.upgrade_in_event_loop(move |ui| me.load_progress(&ui, id, generation, n));
            })
        };
        let task = self.b.run_abortable(
            async move {
                let started = std::time::Instant::now();
                let count = async {
                    if with_count {
                        Some(cq::count(core.clone(), req.session.clone(), req.db.clone(), req.coll.clone(), req.filter.clone(), req.timeout_ms).await)
                    } else {
                        None
                    }
                };
                let (count, page) = tokio::join!(count, cq::fetch_page(core.clone(), req.clone(), progress));
                (count, page, started.elapsed().as_millis() as u64)
            },
            move |ui, (count, page, ms)| me.apply(ui, id, generation, count, page, ms),
        );
        // A superseded load's result would be dropped by the generation guard: stop it now.
        let mut st = lock(&self.st);
        match st.tab(id) {
            Some(t) if t.generation == generation => {
                if let Some(old) = t.load_task.replace(task) {
                    old.abort();
                }
            }
            _ => task.abort(),
        }
    }

    /// Show all progress of load `generation` (throttled by the core): documents read so far.
    pub(crate) fn load_progress(&self, ui: &AppWindow, id: u64, generation: u64, read: u64) {
        let shown = {
            let mut st = lock(&self.st);
            let shown = st.shown == Some(id);
            let Some(t) = st.tab(id).filter(|t| t.generation == generation && t.loading) else { return };
            t.progress = read;
            shown
        };
        if shown {
            ui.global::<CollUi>().set_load_done(read.min(i32::MAX as u64) as i32);
        }
    }

    /// Cancel of a running Show all: the load stops and the page on screen stays.
    pub(super) fn cancel_load(self: &Arc<Self>, id: u64) {
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id).filter(|t| t.loading) else { return };
            t.generation += 1; // a result already on its way is dropped
            t.loading = false;
            t.load_started = None;
            t.all_pending = false;
            t.progress = 0;
            if let Some(task) = t.load_task.take() {
                task.abort();
            }
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    pub(crate) fn apply(self: &Arc<Self>, ui: &AppWindow, id: u64, generation: u64, count: Option<Result<usize, String>>, page: Result<cq::PageResult, String>, ms: u64) {
        let (error, docs, depth, offset) = {
            let mut st = lock(&self.st);
            let depth = st.depth;
            let Some(t) = st.tab(id) else { return }; // closed meanwhile
            if t.generation != generation {
                return; // a newer load owns the tab
            }
            t.loading = false;
            t.load_started = None;
            let show_all = std::mem::take(&mut t.all_pending);
            t.progress = 0;
            let mut error = None;
            match count {
                Some(Ok(n)) => {
                    t.total = n;
                    t.page = clamp_page(t.page as f64, t.page_count());
                }
                Some(Err(e)) => error = Some(e),
                None => {}
            }
            let mut docs: Option<Vec<RawDoc>> = None;
            match page {
                Ok(p) => {
                    t.last_ms = Some(ms);
                    t.last_skip = p.used_skip;
                    t.loaded = p.loaded;
                    t.all_shown |= show_all;
                    if t.all_shown {
                        t.total = t.total.max(p.docs.len());
                    }
                    t.loaded_once = true;
                    docs = Some(p.docs);
                }
                Err(e) => error = Some(e),
            }
            let offset = if t.all_shown { 0 } else { skip_for(t.page, t.page_size) };
            t.load_error = error.clone();
            (error, docs, depth, offset)
        };
        let arrived = docs.is_some();
        if let Some(docs) = docs {
            gb::set_page(id, &docs, depth, offset);
        }
        if arrived {
            self.peek_sync(id);
        }
        self.push(ui);
        // The error stays above the grid until the next load (0.6.0 ResultTable `.error`).
        if let Some(e) = error {
            ui.set_status(msg("app_query_failed", &[&e]));
        }
    }

    pub(super) fn go_to_page(self: &Arc<Self>, id: u64, n: f64) {
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            let target = clamp_page(n, t.page_count());
            if t.all_shown || (target == t.page && t.loaded.is_some()) {
                return;
            }
            t.page = target;
        }
        self.load(id, false);
    }

    pub(super) fn set_page_size(self: &Arc<Self>, id: u64, n: i32) {
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            let size = if n >= 1 { n as usize } else { DEFAULT_PAGE_SIZE };
            if size == t.page_size {
                return;
            }
            t.page_size = size;
            t.page = 1;
        }
        self.load(id, false);
    }

    pub(super) fn show_all(self: &Arc<Self>, id: u64, confirmed: bool) {
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            if !confirmed && t.total > SHOW_ALL_WARN_THRESHOLD {
                let total = t.total;
                self.b.with_ui(|ui| {
                    let g = ui.global::<CollUi>();
                    g.set_confirm_show_all_count(total.min(i32::MAX as usize) as i32);
                    g.set_confirm_show_all_open(true);
                });
                return;
            }
        }
        self.start_load(id, false, true);
    }

    pub(super) fn back_to_paged(self: &Arc<Self>, id: u64) {
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            t.all_shown = false;
            t.page = 1;
            t.loaded = None;
        }
        self.load(id, false);
    }
}
