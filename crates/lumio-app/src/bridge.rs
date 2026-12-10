//! Core ↔ UI bridge.
//!
//! Threading rule: Slint owns the main thread; async work (MongoDB, file I/O) runs on the tokio
//! runtime; results come back to the UI thread with `slint::Weak::upgrade_in_event_loop`. Never block
//! the UI thread on I/O. Only plain `Send` data crosses threads; Slint models are built on the UI thread.

use std::future::Future;
use std::sync::{Mutex, MutexGuard};

use lumio_core::Core;

use slint::ComponentHandle;

use crate::{AppWindow, ShellUi};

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

    /// [`Bridge::run`] that can be stopped: aborting the handle drops `work` (`done` never runs).
    pub fn run_abortable<T, F, D>(&self, work: F, done: D) -> tokio::task::AbortHandle
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
        D: FnOnce(&AppWindow, T) + Send + 'static,
    {
        let ui = self.ui.clone();
        self.rt
            .spawn(async move {
                let value = work.await;
                let _ = ui.upgrade_in_event_loop(move |ui| done(&ui, value));
            })
            .abort_handle()
    }

    /// [`Bridge::run`] for foreground work the user waits for: the status bar shows `label` (a message
    /// key, 0.6.0 `activity.begin`) until every such operation has finished. Background polls use `run`.
    pub fn run_busy<T, F, D>(&self, label: &'static str, work: F, done: D)
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
        D: FnOnce(&AppWindow, T) + Send + 'static,
    {
        let shown = crate::controllers::activity::begin(label);
        let _ = self.ui.upgrade_in_event_loop(move |ui| ui.global::<ShellUi>().set_activity(shown.into()));
        let ui = self.ui.clone();
        self.rt.spawn(async move {
            let value = work.await;
            let _ = ui.upgrade_in_event_loop(move |ui| {
                ui.global::<ShellUi>().set_activity(crate::controllers::activity::end().into());
                done(&ui, value);
            });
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
