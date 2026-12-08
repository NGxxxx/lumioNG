//! Transient notifications (ToastHost, 0.6.0 `toast.svelte.ts`). UI thread only: call from callbacks
//! or from a `Bridge::run` completion. A toast may carry one action button ("Undo"): clicking it
//! dismisses the toast and runs the action.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::{AppWindow, Msg, Toast, ToastLevel};

const TTL: Duration = Duration::from_secs(6);
const MAX_VISIBLE: usize = 4;

static NEXT_ID: AtomicI32 = AtomicI32::new(1);

type Action = Box<dyn FnOnce(&AppWindow)>;

thread_local! {
    /// Actions of the toasts on screen, by toast id.
    static ACTIONS: RefCell<HashMap<i32, Action>> = RefCell::new(HashMap::new());
}

pub fn init(ui: &AppWindow) {
    ui.set_toasts(ModelRc::new(VecModel::<Toast>::default()));
    let weak = ui.as_weak();
    ui.on_dismiss_toast(move |id| {
        if let Some(ui) = weak.upgrade() {
            remove(&ui, id);
        }
    });
    let weak = ui.as_weak();
    ui.on_toast_action(move |id| {
        if let Some(ui) = weak.upgrade() {
            run_action(&ui, id);
        }
    });
}

fn with_model(ui: &AppWindow, f: impl FnOnce(&VecModel<Toast>)) {
    let model = ui.get_toasts();
    if let Some(v) = model.as_any().downcast_ref::<VecModel<Toast>>() {
        f(v);
    }
}

/// Shows `msg` for a few seconds.
pub fn push(ui: &AppWindow, level: ToastLevel, msg: Msg) {
    show(ui, level, msg, Msg::default(), TTL, None);
}

/// Shows `msg` with an action button labelled `action` for `ttl`; a click dismisses the toast and
/// runs `f` (0.6.0 `toast.push(…, { label, run })`). Returns the toast id.
pub fn push_action(ui: &AppWindow, level: ToastLevel, msg: Msg, action: Msg, ttl: Duration, f: impl FnOnce(&AppWindow) + 'static) -> i32 {
    show(ui, level, msg, action, ttl, Some(Box::new(f)))
}

fn show(ui: &AppWindow, level: ToastLevel, msg: Msg, action: Msg, ttl: Duration, f: Option<Action>) -> i32 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut dropped = Vec::new();
    with_model(ui, |v| {
        while v.row_count() >= MAX_VISIBLE {
            dropped.push(v.row_data(0).map_or(0, |t| t.id));
            v.remove(0);
        }
        v.push(Toast { id, msg, level, action });
    });
    ACTIONS.with(|a| {
        let mut a = a.borrow_mut();
        for d in dropped {
            a.remove(&d);
        }
        if let Some(f) = f {
            a.insert(id, f);
        }
    });
    let weak = ui.as_weak();
    slint::Timer::single_shot(ttl, move || {
        if let Some(ui) = weak.upgrade() {
            remove(&ui, id);
        }
    });
    id
}

/// Runs a toast's action and dismisses it (0.6.0 `runAction`).
pub fn run_action(ui: &AppWindow, id: i32) {
    let f = ACTIONS.with(|a| a.borrow_mut().remove(&id));
    remove(ui, id);
    if let Some(f) = f {
        f(ui);
    }
}

fn remove(ui: &AppWindow, id: i32) {
    ACTIONS.with(|a| a.borrow_mut().remove(&id));
    with_model(ui, |v| {
        if let Some(i) = v.iter().position(|t| t.id == id) {
            v.remove(i);
        }
    });
}
