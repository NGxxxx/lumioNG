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
    /// A panic in `work` never leaves the caller waiting: `done` gets [`Recover::panicked`] after an
    /// "Internal error" toast.
    pub fn run<T, F, D>(&self, work: F, done: D)
    where
        T: Recover + Send + 'static,
        F: Future<Output = T> + Send + 'static,
        D: FnOnce(&AppWindow, T) + Send + 'static,
    {
        self.spawn(work, false, done);
    }

    /// [`Bridge::run`] that can be stopped: aborting the handle drops `work` (`done` never runs).
    pub fn run_abortable<T, F, D>(&self, work: F, done: D) -> tokio::task::AbortHandle
    where
        T: Recover + Send + 'static,
        F: Future<Output = T> + Send + 'static,
        D: FnOnce(&AppWindow, T) + Send + 'static,
    {
        self.spawn(work, false, done)
    }

    /// [`Bridge::run`] for foreground work the user waits for: the status bar shows `label` (a message
    /// key, 0.6.0 `activity.begin`) until every such operation has finished. Background polls use `run`.
    pub fn run_busy<T, F, D>(&self, label: &'static str, work: F, done: D)
    where
        T: Recover + Send + 'static,
        F: Future<Output = T> + Send + 'static,
        D: FnOnce(&AppWindow, T) + Send + 'static,
    {
        let shown = crate::controllers::activity::begin(label);
        let _ = self.ui.upgrade_in_event_loop(move |ui| ui.global::<ShellUi>().set_activity(shown.into()));
        self.spawn(work, true, done);
    }

    /// `work` on its own task, so a panic comes back as a `JoinError` instead of losing `done`;
    /// `busy` ends the activity begun by `run_busy` (also after a panic or an abort).
    fn spawn<T, F, D>(&self, work: F, busy: bool, done: D) -> tokio::task::AbortHandle
    where
        T: Recover + Send + 'static,
        F: Future<Output = T> + Send + 'static,
        D: FnOnce(&AppWindow, T) + Send + 'static,
    {
        let ui = self.ui.clone();
        let task = self.rt.spawn(work);
        let abort = task.abort_handle();
        self.rt.spawn(async move {
            let (value, panic) = settle(task).await;
            let _ = ui.upgrade_in_event_loop(move |ui| {
                if busy {
                    ui.global::<ShellUi>().set_activity(crate::controllers::activity::end().into());
                }
                if let Some(text) = panic {
                    crate::controllers::toasts::push(&ui, crate::ToastLevel::Error, crate::msg::msg("app_task_failed", &[&text]));
                }
                if let Some(v) = value {
                    done(&ui, v);
                }
            });
        });
        abort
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

/// A finished task: its value, or [`Recover::panicked`] plus the panic text; `(None, None)` when it
/// was aborted.
async fn settle<T: Recover>(task: tokio::task::JoinHandle<T>) -> (Option<T>, Option<String>) {
    match task.await {
        Ok(v) => (Some(v), None),
        Err(e) if e.is_panic() => (Some(T::panicked()), Some(panic_text(e.into_panic()))),
        Err(_) => (None, None),
    }
}

/// The panic payload's message (a `&str` or `String` panic), else a generic text.
fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "task panicked".into())
}

/// What a background task's `done` receives when the task panicked: an error value, or "nothing".
/// The panic itself is already reported by an "Internal error" toast.
pub trait Recover {
    fn panicked() -> Self;
}

/// Error types a panicked task's `Result` carries.
pub trait PanicError {
    fn panicked() -> Self;
}

const PANICKED: &str = "Internal error: the operation failed unexpectedly";

impl<T, E: PanicError> Recover for Result<T, E> {
    fn panicked() -> Self {
        Err(E::panicked())
    }
}
impl<T> Recover for Option<T> {
    fn panicked() -> Self {
        None
    }
}
impl<T> Recover for Vec<T> {
    fn panicked() -> Self {
        Vec::new()
    }
}
impl Recover for () {
    fn panicked() -> Self {}
}
impl Recover for bool {
    fn panicked() -> Self {
        false
    }
}
macro_rules! recover_zero {
    ($($t:ty),*) => {$(impl Recover for $t {
        fn panicked() -> Self {
            Self::default()
        }
    })*};
}
recover_zero!(u64, usize, f64, std::time::Duration);
macro_rules! recover_tuple {
    ($($t:ident),*) => {
        impl<$($t: Recover),*> Recover for ($($t,)*) {
            fn panicked() -> Self {
                ($($t::panicked(),)*)
            }
        }
    };
}
recover_tuple!(A, B);
recover_tuple!(A, B, C);
recover_tuple!(A, B, C, D);
recover_tuple!(A, B, C, D, E);
/// Unknown server: the parser's own default.
impl Recover for lumio_domain::index_usage::ServerTraits {
    fn panicked() -> Self {
        lumio_domain::index_usage::parse_server_traits(None)
    }
}
/// Only the error path reads a panicked undo's entry (its toast): an empty placeholder.
impl Recover for lumio_domain::undo::UndoEntry {
    fn panicked() -> Self {
        lumio_domain::undo::UndoEntry { id: 0, session_id: String::new(), db: String::new(), coll: String::new(), at: 0, kind: lumio_domain::undo::UndoKind::Delete { docs: Vec::new() } }
    }
}
impl PanicError for lumio_core::error::AppError {
    fn panicked() -> Self {
        lumio_core::error::AppError::Query(PANICKED.into())
    }
}
impl PanicError for String {
    fn panicked() -> Self {
        PANICKED.into()
    }
}
impl PanicError for crate::Msg {
    fn panicked() -> Self {
        crate::msg::raw(PANICKED)
    }
}
/// `Err(false)`: a failure that is not a missing permission (server metrics poll).
impl PanicError for bool {
    fn panicked() -> Self {
        false
    }
}
impl PanicError for std::io::Error {
    fn panicked() -> Self {
        std::io::Error::other(PANICKED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_payloads_become_text() {
        assert_eq!(panic_text(Box::new("boom")), "boom");
        assert_eq!(panic_text(Box::new(String::from("bad index"))), "bad index");
        assert_eq!(panic_text(Box::new(3_u8)), "task panicked");
    }

    #[test]
    fn a_panicking_task_still_settles_with_an_error_and_an_aborted_one_does_not() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let ok = tokio::spawn(async { Ok::<u8, String>(1) });
            assert_eq!(settle(ok).await, (Some(Ok(1)), None));
            let boom = tokio::spawn(async {
                if true {
                    panic!("boom");
                }
                Ok::<u8, String>(1)
            });
            let (v, text) = settle(boom).await;
            assert!(matches!(v, Some(Err(_))));
            assert_eq!(text.as_deref(), Some("boom"));
            let slow = tokio::spawn(async {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                Ok::<u8, String>(1)
            });
            slow.abort();
            assert_eq!(settle(slow).await, (None, None));
        });
    }

    #[test]
    fn a_panicked_result_is_an_error() {
        let r: Result<u8, lumio_core::error::AppError> = Recover::panicked();
        assert!(r.is_err());
        assert_eq!(<Option<u8> as Recover>::panicked(), None);
    }
}
