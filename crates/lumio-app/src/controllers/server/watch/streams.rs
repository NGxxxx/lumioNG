//! The runtime side of a Watch tab: starting / stopping the change stream and the profiler
//! follow, and folding their batches into the tab.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use lumio_core::services::profiler::{profile_watch_start, ProfileStart};
use lumio_core::services::query;
use lumio_core::services::watch::{watch_start, WatchMessage, WatchStart};
use lumio_core::state::AppState;
use lumio_core::Sink;
use lumio_domain::change_events::to_change_event;
use lumio_domain::doc::Doc;
use lumio_domain::mongosh::{set_profiling_level_cmd, watch_cmd};
use lumio_domain::profile_entries::to_query_entry;
use slint::ComponentHandle;

use crate::bridge::lock;
use crate::msg::{error_msg, raw, raw_error_text};
use crate::WatchUi;

use super::*;

impl Watch {
    pub(super) fn toggle_changes(self: &Arc<Self>, s: Scope) {
        let live = lock(&self.st).tabs.get(&s).is_some_and(|t| matches!(t.changes.status, "recording" | "starting"));
        if live {
            let id = {
                let mut st = lock(&self.st);
                let Some(t) = st.tabs.get_mut(&s) else { return };
                t.changes.status = "paused";
                t.changes.watch_id.take()
            };
            if let Some(id) = id {
                self.stop(&s.session, id);
            }
            self.b.with_ui(|ui| self.push(ui));
        } else {
            self.start_changes(s);
        }
    }

    pub(super) fn start_changes(self: &Arc<Self>, s: Scope) {
        let id = format!("w{}", WATCH_SEQ.fetch_add(1, Ordering::Relaxed) + 1);
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tabs.get_mut(&s) else { return };
            if t.changes.status == "recording" {
                return;
            }
            let c = &mut t.changes;
            c.status = "starting";
            c.error = None;
            c.denied = false;
            // Changes made while paused were not seen: earlier states can no longer serve as "before".
            c.known.clear();
            c.watch_id = Some(id.clone());
        }
        self.b.with_ui(|ui| self.push(ui));
        let me = self.clone();
        let (key, wid) = (s.clone(), id.clone());
        let sink = Sink::new(move |m: WatchMessage| me.on_changes(&key, &wid, m));
        let (core, me, key, wid) = (self.b.core.clone(), self.clone(), s.clone(), id);
        let seeder = self.clone();
        let t0 = std::time::Instant::now();
        self.b.run(
            async move {
                // One-document watch: the document as it is now is the "before" of its first change
                // (0.6.0 `seedBaseline`; a failed read only loses that diff).
                if let (false, Some(coll)) = (s.id.is_empty(), s.coll()) {
                    if let Ok(Some(text)) = query::find_by_id(s.session.clone(), s.db.clone(), coll, s.id.clone(), core.clone(), core.state::<AppState>()).await {
                        if let Ok(doc) = serde_json::from_str::<Doc>(&text) {
                            seeder.seed_known(&s, &wid, doc);
                        }
                    }
                }
                watch_start(s.session.clone(), wid.clone(), s.db(), s.coll(), s.pipeline(), sink, core.state::<AppState>()).await.map(|r| (r, wid))
            },
            move |ui, res| {
                let mut stop = None;
                let mut logged = None;
                {
                    let mut st = lock(&me.st);
                    let Some(t) = st.tabs.get_mut(&key) else {
                        // Closed while the stream was opening: it registered after our stop.
                        if let Ok((WatchStart::Started { .. }, wid)) = res {
                            stop = Some(wid);
                        }
                        drop(st);
                        if let Some(wid) = stop {
                            me.stop(&key.session, wid);
                        }
                        return;
                    };
                    let c = &mut t.changes;
                    match res {
                        Ok((r, wid)) if c.watch_id.as_deref() != Some(wid.as_str()) => {
                            // Paused meanwhile.
                            if matches!(r, WatchStart::Started { .. }) {
                                stop = Some(wid);
                            }
                        }
                        Ok((WatchStart::Standalone, _)) => {
                            c.watch_id = None;
                            c.status = "standalone";
                        }
                        Ok((WatchStart::Started { pre_images }, _)) => {
                            c.pre_images = pre_images;
                            c.status = "recording";
                            logged = Some(watch_cmd(key.db().is_some(), key.coll().as_deref(), None));
                        }
                        Err(e) => {
                            if c.watch_id.is_some() {
                                c.watch_id = None;
                                c.status = "error";
                                c.denied = is_denied(&raw_error_text(&e));
                                c.error = Some(error_msg(&e));
                            }
                        }
                    }
                }
                if let Some(wid) = stop {
                    me.stop(&key.session, wid);
                }
                if let Some(cmd) = logged {
                    me.log(&key.session, cmd, t0.elapsed().as_millis() as u64);
                }
                me.push_if_shown(ui, &key);
            },
        );
    }

    /// Records the watched document of a one-document scope as known before stream `wid` starts.
    pub(super) fn seed_known(&self, key: &Scope, wid: &str, doc: Doc) {
        let mut st = lock(&self.st);
        let Some(c) = st.tabs.get_mut(key).map(|t| &mut t.changes) else { return };
        if c.watch_id.as_deref() == Some(wid) {
            c.known.set(&seed_key(key), doc);
        }
    }

    /// A message of stream `wid` (runtime thread).
    pub(super) fn on_changes(&self, key: &Scope, wid: &str, m: WatchMessage) {
        let mut st = lock(&self.st);
        let Some(t) = st.tabs.get_mut(key) else { return };
        let c = &mut t.changes;
        if c.watch_id.as_deref() != Some(wid) {
            return; // a late batch from a stream already stopped
        }
        match m {
            WatchMessage::Events { events, sizes } => {
                let at = now_ms();
                let mut batch = Vec::with_capacity(events.len());
                for (i, raw) in events.iter().enumerate() {
                    let Ok(doc) = serde_json::from_str::<Doc>(raw.get()) else { continue };
                    c.seq += 1;
                    batch.push(to_change_event(doc, c.seq, at, sizes.get(i).copied().unwrap_or(0), &mut c.known));
                }
                c.dropped += append_bounded(&mut c.events, batch, MAX_CHANGE_MEM, |e| e.mem);
                if let (Some(sel), Some(first)) = (c.selected, c.events.first()) {
                    if sel < first.seq {
                        c.selected = None;
                    }
                }
            }
            WatchMessage::Error { message } => {
                c.watch_id = None;
                c.status = "error";
                c.denied = is_denied(&message);
                c.error = Some(raw(message));
            }
            WatchMessage::Ended => {
                c.watch_id = None;
                c.status = "ended";
            }
        }
        if st.shown.as_ref() == Some(key) {
            st.dirty = true;
        }
    }

    // ---- queries -------------------------------------------------------------------------------

    pub(super) fn start_queries(self: &Arc<Self>, s: Scope) {
        let Some(db) = s.db() else { return };
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<WatchUi>();
        let capture_all = g.get_q_capture_all();
        let slowms = g.get_q_slowms().trim().parse::<f64>().map(|v| v.round().max(0.0) as i64).unwrap_or(100);
        let id = format!("q{}", WATCH_SEQ.fetch_add(1, Ordering::Relaxed) + 1);
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tabs.get_mut(&s) else { return };
            let q = &mut t.queries;
            if matches!(q.status, "recording" | "starting") {
                return;
            }
            q.status = "starting";
            q.error = None;
            q.capture_all = capture_all;
            q.slowms = slowms;
            q.watch_id = Some(id.clone());
        }
        self.push(&ui);
        let level = if capture_all { 2 } else { 1 };
        let me = self.clone();
        let (key, wid) = (s.clone(), id.clone());
        let sink = Sink::new(move |m: WatchMessage| me.on_queries(&key, &wid, m));
        let (core, me, key) = (self.b.core.clone(), self.clone(), s.clone());
        let t0 = std::time::Instant::now();
        self.b.run(
            async move { profile_watch_start(s.session.clone(), id.clone(), db, s.coll(), level, slowms, sink, core.state::<AppState>()).await.map(|r| (r, id)) },
            move |ui, res| {
                let mut stop = None;
                let mut logged = false;
                {
                    let mut st = lock(&me.st);
                    match st.tabs.get_mut(&key) {
                        None => {
                            if let Ok((ProfileStart::Started { .. }, wid)) = res {
                                stop = Some(wid);
                            }
                        }
                        Some(t) => {
                            let q = &mut t.queries;
                            match res {
                                Ok((r, wid)) if q.watch_id.as_deref() != Some(wid.as_str()) => {
                                    if matches!(r, ProfileStart::Started { .. }) {
                                        stop = Some(wid);
                                    }
                                }
                                Ok((r, _)) => {
                                    q.status = "unavailable";
                                    q.watch_id = match r {
                                        ProfileStart::Started { .. } => {
                                            q.status = "recording";
                                            logged = true;
                                            q.watch_id.take()
                                        }
                                        _ => None,
                                    };
                                    q.unavailable = match r {
                                        ProfileStart::Started { .. } => ("", String::new()),
                                        ProfileStart::Mongos => ("mongos", String::new()),
                                        ProfileStart::ReadOnly => ("readOnly", String::new()),
                                        ProfileStart::Denied { message } => ("denied", message),
                                        ProfileStart::Unsupported { message } => ("unsupported", message),
                                    };
                                }
                                Err(e) => {
                                    if q.watch_id.take().is_some() {
                                        q.status = "error";
                                        q.error = Some(error_msg(&e));
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(wid) = stop {
                    me.stop(&key.session, wid);
                }
                if logged {
                    me.log(&key.session, set_profiling_level_cmd(level as i64, slowms), t0.elapsed().as_millis() as u64);
                }
                me.push_if_shown(ui, &key);
            },
        );
    }

    pub(super) fn pause_queries(self: &Arc<Self>, s: &Scope) {
        let id = {
            let mut st = lock(&self.st);
            let Some(t) = st.tabs.get_mut(s) else { return };
            t.queries.status = "paused";
            t.queries.watch_id.take()
        };
        if let Some(id) = id {
            self.stop(&s.session, id);
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    pub(super) fn on_queries(&self, key: &Scope, wid: &str, m: WatchMessage) {
        let mut st = lock(&self.st);
        let Some(t) = st.tabs.get_mut(key) else { return };
        let q = &mut t.queries;
        if q.watch_id.as_deref() != Some(wid) {
            return;
        }
        match m {
            WatchMessage::Events { events, sizes } => {
                let at = now_ms();
                let mut batch = Vec::with_capacity(events.len());
                for (i, raw) in events.iter().enumerate() {
                    let Ok(doc) = serde_json::from_str::<Doc>(raw.get()) else { continue };
                    q.seq += 1;
                    batch.push(to_query_entry(doc, q.seq, at, sizes.get(i).copied().unwrap_or(0)));
                }
                q.dropped += append_bounded(&mut q.entries, batch, MAX_CHARS, |e| e.size);
                if let (Some(sel), Some(first)) = (q.selected, q.entries.first()) {
                    if sel < first.seq {
                        q.selected = None;
                    }
                }
            }
            WatchMessage::Error { message } => {
                q.watch_id = None;
                q.status = "error";
                q.error = Some(raw(message));
            }
            WatchMessage::Ended => {
                q.watch_id = None;
                q.status = "error";
                q.error = None;
            }
        }
        if st.shown.as_ref() == Some(key) {
            st.dirty = true;
        }
    }
}
