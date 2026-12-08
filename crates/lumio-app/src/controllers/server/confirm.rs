//! The destructive confirm of the server screens (port of `DestructiveDialog.svelte` /
//! `destructiveGate.svelte.ts` as far as these screens use it): one pending action at a time; the
//! friction comes from `lumio_domain::confirm_policy` (typed name on PROD where the policy says so).

use std::sync::{Arc, Mutex};

use lumio_domain::confirm_policy::{confirm_level, ConfirmLevel, DestructiveOp};
use lumio_domain::environment::Environment;
use slint::ComponentHandle;

use crate::bridge::lock;
use crate::{AppWindow, Msg, ServerUi};

type Action = Box<dyn FnOnce(&AppWindow) + Send>;

/// What the dialog shows.
pub struct Ask {
    pub title: Msg,
    pub message: Msg,
    pub detail: String,
    pub action: Msg,
    /// The name to type ("" = plain confirm).
    pub expect: String,
    pub prod: bool,
}

impl Ask {
    /// Dialog for `op` on a session of environment `env` (persisted string); `name` is what a typed
    /// confirm asks for (opid, user name…).
    pub fn policy(op: DestructiveOp, env: &str, name: &str, title: Msg, message: Msg, action: Msg) -> (Ask, bool) {
        let env = Environment::parse(env).unwrap_or_default();
        let level = confirm_level(env, op, None);
        let ask = Ask {
            title,
            message,
            detail: String::new(),
            action,
            expect: if level == ConfirmLevel::Type { name.to_string() } else { String::new() },
            prod: env == Environment::Prod,
        };
        (ask, level == ConfirmLevel::None)
    }
}

#[derive(Default)]
pub struct Confirm {
    pending: Mutex<Option<Action>>,
    path: Mutex<Option<PathAction>>,
}

type PathAction = Box<dyn FnOnce(&AppWindow, String) + Send>;

impl Confirm {
    pub fn new() -> Arc<Confirm> {
        Arc::new(Confirm::default())
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<ServerUi>();
        let (me, weak) = (self.clone(), ui.as_weak());
        g.on_confirm(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.global::<ServerUi>().set_confirm_open(false);
            let action = lock(&me.pending).take();
            if let Some(run) = action {
                run(&ui);
            }
        });
        let (me, weak) = (self.clone(), ui.as_weak());
        g.on_cancel_confirm(move || {
            lock(&me.pending).take();
            if let Some(ui) = weak.upgrade() {
                ui.global::<ServerUi>().set_confirm_open(false);
            }
        });
        let (me, weak) = (self.clone(), ui.as_weak());
        g.on_path_accept(move || {
            let Some(ui) = weak.upgrade() else { return };
            let g = ui.global::<ServerUi>();
            let path = g.get_path_value().trim().to_string();
            if path.is_empty() {
                return;
            }
            g.set_path_open(false);
            let action = lock(&me.path).take();
            if let Some(run) = action {
                run(&ui, path);
            }
        });
        let (me, weak) = (self.clone(), ui.as_weak());
        g.on_path_cancel(move || {
            lock(&me.path).take();
            if let Some(ui) = weak.upgrade() {
                ui.global::<ServerUi>().set_path_open(false);
            }
        });
    }

    /// Asks for a file path (typed: no file dialogs, ruling 19); `run` gets the trimmed path.
    pub fn ask_path(&self, ui: &AppWindow, title: Msg, initial: String, run: impl FnOnce(&AppWindow, String) + Send + 'static) {
        *lock(&self.path) = Some(Box::new(run));
        let g = ui.global::<ServerUi>();
        g.set_path_title(title);
        g.set_path_value(initial.into());
        g.set_path_open(true);
    }

    /// Opens the dialog; `run` runs on confirm (never on cancel). Replaces an unanswered question.
    pub fn ask(&self, ui: &AppWindow, ask: Ask, run: impl FnOnce(&AppWindow) + Send + 'static) {
        *lock(&self.pending) = Some(Box::new(run));
        let g = ui.global::<ServerUi>();
        g.set_confirm_title(ask.title);
        g.set_confirm_message(ask.message);
        g.set_confirm_detail(ask.detail.into());
        g.set_confirm_action(ask.action);
        g.set_confirm_expect(ask.expect.into());
        g.set_confirm_prod(ask.prod);
        g.set_confirm_open(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg::raw;

    #[test]
    fn kill_op_asks_for_the_typed_opid_on_prod_only() {
        let (a, skip) = Ask::policy(DestructiveOp::KillOp, "prod", "42", raw("t"), raw("m"), raw("a"));
        assert_eq!(a.expect, "42");
        assert!(a.prod && !skip);
        let (a, skip) = Ask::policy(DestructiveOp::KillOp, "dev", "42", raw("t"), raw("m"), raw("a"));
        assert_eq!(a.expect, "");
        assert!(!a.prod && !skip);
        let (_, skip) = Ask::policy(DestructiveOp::SetValidator, "", "x", raw("t"), raw("m"), raw("a"));
        assert!(skip, "no confirm outside PROD for low-risk operations");
    }
}
