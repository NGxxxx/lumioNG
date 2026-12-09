//! Background tasks shown in the status bar (port of `jobs.svelte.ts` + `JobsIndicator.svelte`):
//! long work that keeps running while its screen is elsewhere (GridFS downloads, compare / sync).
//! Finished tasks stay listed for a minute, then drop off. UI thread only.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::bridge::{lock, Bridge};
use crate::controllers::toasts;
use crate::msg::msg;
use crate::{AppWindow, JobRow, ToastLevel, ToolsUi};

/// Legacy `KEEP_FINISHED_MS`.
pub const KEEP_FINISHED: Duration = Duration::from_secs(60);

type Cancel = Box<dyn Fn() + Send + Sync>;

struct Job {
    id: u64,
    label: String,
    state: &'static str,
    progress: String,
    cancel: Option<Cancel>,
    finished: Option<Instant>,
}

#[derive(Default)]
struct State {
    jobs: Vec<Job>,
    next: u64,
}

pub struct Jobs {
    b: Bridge,
    st: Mutex<State>,
    on_change: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
}

/// Which finished jobs to drop at `now`.
pub fn expired(finished: Option<Instant>, now: Instant) -> bool {
    finished.is_some_and(|f| now.duration_since(f) >= KEEP_FINISHED)
}

impl Jobs {
    pub fn new(b: Bridge) -> Arc<Jobs> {
        Arc::new(Jobs { b, st: Mutex::new(State::default()), on_change: std::sync::OnceLock::new() })
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<ToolsUi>();
        let me = self.clone();
        g.on_cancel_job(move |i| {
            let st = lock(&me.st);
            if let Some(c) = usize::try_from(i).ok().and_then(|i| st.jobs.get(i)).and_then(|j| j.cancel.as_ref()) {
                c();
            }
        });
        let me = self.clone();
        g.on_dismiss_job(move |i| {
            {
                let mut st = lock(&me.st);
                if let Ok(i) = usize::try_from(i) {
                    if i < st.jobs.len() && st.jobs[i].state != "running" {
                        st.jobs.remove(i);
                    }
                }
            }
            me.b.with_ui(|ui| me.push(ui));
        });
    }

    /// Called after every push (the jobs list changed); starts / stops the server tick.
    pub fn set_on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.on_change.set(Box::new(f));
    }

    /// Listed jobs, running or finished and awaiting expiry.
    pub fn len(&self) -> usize {
        lock(&self.st).jobs.len()
    }

    /// How many jobs are still running (quit / disconnect confirmations).
    pub fn running(&self) -> usize {
        lock(&self.st).jobs.iter().filter(|j| j.state == "running").count()
    }

    /// Lists a running job; `cancel` (if any) is offered in the list. Returns its id.
    pub fn register(&self, label: String, cancel: Option<Cancel>) -> u64 {
        let id = {
            let mut st = lock(&self.st);
            st.next += 1;
            let id = st.next;
            st.jobs.push(Job { id, label, state: "running", progress: String::new(), cancel, finished: None });
            id
        };
        self.b.with_ui(|ui| self.push(ui));
        id
    }

    pub fn progress(&self, id: u64, text: String) {
        if let Some(j) = lock(&self.st).jobs.iter_mut().find(|j| j.id == id) {
            j.progress = text;
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    /// Marks the job done / failed / cancelled; with `toast_failure` a failure also toasts (for jobs
    /// whose screen does not toast itself).
    pub fn finish(&self, id: u64, state: &'static str, toast_failure: bool) {
        let label = {
            let mut st = lock(&self.st);
            let Some(j) = st.jobs.iter_mut().find(|j| j.id == id) else { return };
            j.state = state;
            j.cancel = None;
            j.finished = Some(Instant::now());
            j.label.clone()
        };
        self.b.with_ui(|ui| {
            if state == "failed" && toast_failure {
                toasts::push(ui, ToastLevel::Error, msg("jobs_failed_toast", &[&label]));
            }
            self.push(ui);
        });
    }

    /// Drops finished jobs past [`KEEP_FINISHED`] (called by the server tabs' 1 s timer).
    pub fn tick(&self, now: Instant) {
        let changed = {
            let mut st = lock(&self.st);
            let before = st.jobs.len();
            st.jobs.retain(|j| !expired(j.finished, now));
            before != st.jobs.len()
        };
        if changed {
            self.b.with_ui(|ui| self.push(ui));
        }
    }

    pub fn push(&self, ui: &AppWindow) {
        let st = lock(&self.st);
        let rows: Vec<JobRow> = st
            .jobs
            .iter()
            .map(|j| JobRow { label: j.label.as_str().into(), state: j.state.into(), progress: j.progress.as_str().into(), can_cancel: j.cancel.is_some() })
            .collect();
        let g = ui.global::<ToolsUi>();
        g.set_jobs_running(st.jobs.iter().filter(|j| j.state == "running").count() as i32);
        if rows.is_empty() {
            g.set_jobs_open(false);
        }
        g.set_jobs(ModelRc::new(VecModel::from(rows)));
        drop(st);
        if let Some(f) = self.on_change.get() {
            f();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finished_jobs_drop_off_after_a_minute() {
        let t0 = Instant::now();
        assert!(!expired(None, t0 + Duration::from_secs(3600)), "running jobs stay");
        assert!(!expired(Some(t0), t0 + Duration::from_secs(59)));
        assert!(expired(Some(t0), t0 + KEEP_FINISHED));
    }
}
