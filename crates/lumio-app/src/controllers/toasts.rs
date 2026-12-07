//! Transient notifications (ToastHost). UI thread only: call from callbacks or from a `Bridge::run`
//! completion.

use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::{AppWindow, Msg, Toast, ToastLevel};

const TTL: Duration = Duration::from_secs(6);
const MAX_VISIBLE: usize = 4;

static NEXT_ID: AtomicI32 = AtomicI32::new(1);

pub fn init(ui: &AppWindow) {
    ui.set_toasts(ModelRc::new(VecModel::<Toast>::default()));
    let weak = ui.as_weak();
    ui.on_dismiss_toast(move |id| {
        if let Some(ui) = weak.upgrade() {
            remove(&ui, id);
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
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    with_model(ui, |v| {
        while v.row_count() >= MAX_VISIBLE {
            v.remove(0);
        }
        v.push(Toast { id, msg, level });
    });
    let weak = ui.as_weak();
    slint::Timer::single_shot(TTL, move || {
        if let Some(ui) = weak.upgrade() {
            remove(&ui, id);
        }
    });
}

fn remove(ui: &AppWindow, id: i32) {
    with_model(ui, |v| {
        if let Some(i) = v.iter().position(|t| t.id == id) {
            v.remove(i);
        }
    });
}
