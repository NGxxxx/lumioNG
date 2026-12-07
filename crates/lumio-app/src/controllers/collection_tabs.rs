//! Tabs: index 0 is Welcome, then one tab per opened collection (of any open session), each paging
//! through its documents. A reconnect keeps a session's tabs (same session id); closing the session
//! closes only its own tabs.
//! Per-tab data is kept as plain strings here; the window only shows the current tab's table, rebuilt
//! as a Slint model on the UI thread when the tab is shown or its page arrives.

use std::sync::{Arc, Mutex};

use lumio_core::services::query;
use lumio_core::state::AppState;
use slint::{ComponentHandle, ModelRc, SharedString, TableColumn, VecModel};

use super::toasts;
use crate::bridge::{list_items, lock, Bridge};
use crate::msg::msg;
use crate::{AppWindow, PageInfo, TabItem, ToastLevel};

const PAGE_SIZE: i64 = 100;
const QUERY_TIMEOUT_MS: u64 = 30_000;

struct Tab {
    id: u64,
    session: String,
    color: Option<slint::Color>,
    db: String,
    coll: String,
    skip: i64,
    cols: Vec<String>,
    rows: Vec<Vec<String>>,
    /// `(from, to, elapsed ms)` of the page on screen.
    page: Option<(i64, i64, u128)>,
    loading: bool,
}

#[derive(Default)]
struct State {
    tabs: Vec<Tab>,
    /// Index in the tab strip: 0 = Welcome, `i + 1` = `tabs[i]`.
    current: usize,
    next_id: u64,
}

/// The tab to show after closing strip index `closed` (≥ 1) while `current` was shown; `remaining` is
/// the number of collection tabs left. Closing the current tab shows its right neighbour, else the left
/// one (Welcome when none is left).
pub fn index_after_close(current: usize, closed: usize, remaining: usize) -> usize {
    use std::cmp::Ordering::*;
    match closed.cmp(&current) {
        Less => current - 1,
        Equal => closed.min(remaining),
        Greater => current,
    }
}

/// One grid cell as text: `lumio_domain::grid::cell_text`, but dates in the OS time zone (ruling 12).
pub fn local_cell_text(v: &serde_json::Value) -> String {
    use lumio_domain::cell_preview::{preview_cell_local, DEFAULT_PREVIEW_MAX};
    preview_cell_local(Some(v), DEFAULT_PREVIEW_MAX, &crate::local_time::utc_offset_minutes).text.replace('\n', "⏎")
}

/// The skip of the page `delta` pages away, or `None` when there is no such page (before the first).
pub fn next_skip(skip: i64, delta: i64) -> Option<i64> {
    let next = skip + delta * PAGE_SIZE;
    (next >= 0 && next != skip).then_some(next)
}

pub struct CollectionTabs {
    b: Bridge,
    st: Mutex<State>,
}

impl CollectionTabs {
    pub fn new(b: Bridge) -> Arc<CollectionTabs> {
        Arc::new(CollectionTabs { b, st: Mutex::new(State::default()) })
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let me = self.clone();
        ui.on_select_tab(move |i| me.select(i.max(0) as usize));
        let me = self.clone();
        ui.on_close_tab(move |i| me.close(i.max(0) as usize));
        let me = self.clone();
        ui.on_prev_page(move || me.page(-1));
        let me = self.clone();
        ui.on_next_page(move || me.page(1));
        self.push(ui);
    }

    /// Shows the tab of `db.coll` on `session`, opening it (and loading its first page) if needed.
    pub fn open(self: &Arc<Self>, session: String, color: Option<slint::Color>, db: String, coll: String) {
        let load = {
            let mut st = lock(&self.st);
            match st.tabs.iter().position(|t| t.session == session && t.db == db && t.coll == coll) {
                Some(i) => {
                    st.current = i + 1;
                    None
                }
                None => {
                    st.next_id += 1;
                    let id = st.next_id;
                    st.tabs.push(Tab { id, session, color, db, coll, skip: 0, cols: Vec::new(), rows: Vec::new(), page: None, loading: false });
                    st.current = st.tabs.len();
                    Some(id)
                }
            }
        };
        self.b.with_ui(|ui| {
            ui.global::<crate::ServerUi>().invoke_deactivate(); // a server tab must not cover it
            self.push(ui)
        });
        if let Some(id) = load {
            self.load(id);
        }
    }

    /// Closes the tabs of a closed session; the others stay (the current one too, when it survives).
    pub fn close_session(&self, session: &str) {
        {
            let mut st = lock(&self.st);
            let current_id = st.current.checked_sub(1).and_then(|i| st.tabs.get(i)).map(|t| t.id);
            st.tabs.retain(|t| t.session != session);
            st.current = current_id.and_then(|id| st.tabs.iter().position(|t| t.id == id)).map_or(0, |i| i + 1);
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    fn select(&self, index: usize) {
        {
            let mut st = lock(&self.st);
            if index > st.tabs.len() || index == st.current {
                return;
            }
            st.current = index;
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    fn close(&self, index: usize) {
        {
            let mut st = lock(&self.st);
            if index == 0 || index > st.tabs.len() {
                return; // Welcome cannot be closed
            }
            st.tabs.remove(index - 1);
            st.current = index_after_close(st.current, index, st.tabs.len());
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    fn page(self: &Arc<Self>, delta: i64) {
        let id = {
            let mut st = lock(&self.st);
            let current = st.current;
            let Some(tab) = current.checked_sub(1).and_then(|i| st.tabs.get_mut(i)) else { return };
            if tab.loading {
                return;
            }
            let Some(skip) = next_skip(tab.skip, delta) else { return };
            tab.skip = skip;
            tab.id
        };
        self.load(id);
    }

    fn load(self: &Arc<Self>, id: u64) {
        let target = {
            let mut st = lock(&self.st);
            st.tabs.iter_mut().find(|t| t.id == id).map(|t| {
                t.loading = true;
                (t.session.clone(), t.db.clone(), t.coll.clone(), t.skip)
            })
        };
        let Some((session, db, coll, skip)) = target else { return };
        self.b.with_ui(|ui| self.push(ui));
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run(
            async move {
                let started = std::time::Instant::now();
                let res = query::query_page(
                    session,
                    db,
                    coll,
                    skip,
                    PAGE_SIZE,
                    None,
                    None,
                    None,
                    Some(QUERY_TIMEOUT_MS),
                    core.clone(),
                    core.state::<AppState>(),
                )
                .await;
                // Parse and lay out off the UI thread; only plain strings cross to the event loop.
                let table = res.map_err(|e| e.to_string()).map(|raw| {
                    let docs: Vec<serde_json::Value> = raw.iter().filter_map(|r| serde_json::from_str(r.get()).ok()).collect();
                    let cols = lumio_domain::grid::columns(&docs);
                    let rows: Vec<Vec<String>> = docs
                        .iter()
                        .map(|d| cols.iter().map(|c| d.get(c).map(local_cell_text).unwrap_or_default()).collect())
                        .collect();
                    (cols, rows)
                });
                (table, started.elapsed().as_millis())
            },
            move |ui, (table, elapsed)| {
                let error = {
                    let mut st = lock(&me.st);
                    let Some(tab) = st.tabs.iter_mut().find(|t| t.id == id) else { return }; // closed meanwhile
                    tab.loading = false;
                    match table {
                        Ok((cols, rows)) => {
                            let n = rows.len() as i64;
                            tab.page = Some((if n == 0 { 0 } else { tab.skip + 1 }, tab.skip + n, elapsed));
                            tab.cols = cols;
                            tab.rows = rows;
                            None
                        }
                        Err(e) => Some(e),
                    }
                };
                me.push(ui);
                if let Some(e) = error {
                    let m = msg("app_query_failed", &[&e]);
                    ui.set_status(m.clone());
                    toasts::push(ui, ToastLevel::Error, m);
                }
            },
        );
    }

    /// Pushes the tab strip and the current tab's content to the window. UI thread only.
    fn push(&self, ui: &AppWindow) {
        let st = lock(&self.st);
        let mut items = vec![TabItem { title: SharedString::new(), closable: false, ..Default::default() } /* Welcome, titled in tab_bar.slint */];
        items.extend(st.tabs.iter().map(|t| TabItem {
            title: format!("{}.{}", t.db, t.coll).into(),
            closable: true,
            color: t.color.unwrap_or_default(),
            has_color: t.color.is_some(),
        }));
        ui.set_tabs(ModelRc::new(VecModel::from(items)));
        ui.set_current_tab(st.current as i32);

        let tab = st.current.checked_sub(1).and_then(|i| st.tabs.get(i));
        let Some(tab) = tab else {
            ui.set_loading(false);
            return;
        };
        let columns: Vec<TableColumn> = tab
            .cols
            .iter()
            .map(|c| {
                let mut col = TableColumn::default();
                col.title = c.into();
                col.min_width = 120.0;
                col
            })
            .collect();
        let rows: Vec<ModelRc<slint::StandardListViewItem>> = tab.rows.iter().map(|r| list_items(r.iter().cloned())).collect();
        ui.set_columns(ModelRc::new(VecModel::from(columns)));
        ui.set_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_loading(tab.loading);
        ui.set_page_info(match tab.page {
            Some((from, to, ms)) => PageInfo {
                ns: SharedString::from(format!("{}.{}", tab.db, tab.coll)),
                from: from as i32,
                to: to as i32,
                ms: ms.min(i32::MAX as u128) as i32,
            },
            None => PageInfo::default(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_a_tab_left_of_the_current_shifts_the_current_index() {
        assert_eq!(index_after_close(3, 1, 2), 2);
    }

    #[test]
    fn closing_a_tab_right_of_the_current_keeps_it() {
        assert_eq!(index_after_close(1, 2, 1), 1);
        assert_eq!(index_after_close(0, 1, 0), 0);
    }

    #[test]
    fn closing_the_current_tab_shows_the_right_then_left_neighbour_then_welcome() {
        assert_eq!(index_after_close(2, 2, 3), 2); // right neighbour moved into its place
        assert_eq!(index_after_close(3, 3, 2), 2); // was last: left neighbour
        assert_eq!(index_after_close(1, 1, 0), 0); // none left: Welcome
    }

    #[test]
    fn paging_never_goes_before_the_first_page() {
        assert_eq!(next_skip(0, 1), Some(100));
        assert_eq!(next_skip(100, -1), Some(0));
        assert_eq!(next_skip(0, -1), None);
        assert_eq!(next_skip(50, -1), None);
    }
}
