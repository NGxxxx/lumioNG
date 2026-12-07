//! Core ↔ UI bridge.
//!
//! Threading rule: Slint owns the main thread; async work (MongoDB, file I/O) runs on the tokio
//! runtime; results come back to the UI thread with `slint::Weak::upgrade_in_event_loop`. Never block
//! the UI thread on I/O. Only plain `Send` data crosses threads; Slint models are built on the UI thread.

use std::future::Future;
use std::sync::{Mutex, MutexGuard};

use lumio_core::Core;
use slint::{ModelRc, SharedString, StandardListViewItem, VecModel};

use crate::AppWindow;

/// Everything a controller needs to start async work and get back to the window.
#[derive(Clone)]
pub struct Bridge {
    rt: tokio::runtime::Handle,
    pub core: Core,
    pub ui: slint::Weak<AppWindow>,
}

impl Bridge {
    pub fn new(rt: tokio::runtime::Handle, core: Core, ui: slint::Weak<AppWindow>) -> Bridge {
        Bridge { rt, core, ui }
    }

    /// Runs `work` on the runtime, then `done` with its result on the UI thread (skipped if the window is gone).
    pub fn run<T, F, D>(&self, work: F, done: D)
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
        D: FnOnce(&AppWindow, T) + Send + 'static,
    {
        let ui = self.ui.clone();
        self.rt.spawn(async move {
            let value = work.await;
            let _ = ui.upgrade_in_event_loop(move |ui| done(&ui, value));
        });
    }

    /// Runs `f` with the window if it still exists. Call on the UI thread only.
    pub fn with_ui(&self, f: impl FnOnce(&AppWindow)) {
        if let Some(ui) = self.ui.upgrade() {
            f(&ui);
        }
    }
}

/// Locks a controller's state, recovering from a poisoned lock (a panic elsewhere must not freeze the UI).
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A list model of plain strings (StandardListView rows, table cells).
pub fn list_items(texts: impl IntoIterator<Item = String>) -> ModelRc<StandardListViewItem> {
    let v: Vec<StandardListViewItem> = texts.into_iter().map(|t| StandardListViewItem::from(SharedString::from(t))).collect();
    ModelRc::new(VecModel::from(v))
}
