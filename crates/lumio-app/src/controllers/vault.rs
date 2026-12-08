//! Master-password vault (port of `vault.svelte.ts`): only relevant when
//! the OS has no keychain. The dialog is `unlock` while locked, `setup` when offered a first
//! password, `reset` for "forgot".

use std::sync::{Arc, Mutex};

use lumio_core::services::connection;
use lumio_core::vault::VaultSession;
use lumio_domain::vault::{has_file_secrets, is_wrong_password, new_password_problem, NewPasswordProblem, VaultStatus};
use slint::ComponentHandle;

use super::toasts;
use crate::bridge::{lock, Bridge};
use crate::msg::{error_msg, msg};
use crate::{AppWindow, Msg, ToastLevel, VaultUi};

type Waiter = Box<dyn FnOnce(&AppWindow, bool) + Send>;
type Listener = Arc<dyn Fn(&AppWindow) + Send + Sync>;

#[derive(Default)]
struct State {
    status: Option<VaultStatus>,
    /// A save waiting for the vault to become usable (legacy `ensure()` promise).
    waiter: Option<Waiter>,
    /// Called whenever secrets became readable (or were wiped): saved lists reload (legacy `epoch`).
    listeners: Vec<Listener>,
}

pub struct Vault {
    b: Bridge,
    st: Mutex<State>,
}

fn set_dialog(ui: &AppWindow, dialog: &str) {
    let g = ui.global::<VaultUi>();
    g.set_error(Msg::default());
    if g.get_dialog() != dialog {
        g.set_generation(g.get_generation() + 1);
    }
    g.set_dialog(dialog.into());
}

impl Vault {
    pub fn new(b: Bridge) -> Arc<Vault> {
        Arc::new(Vault { b, st: Mutex::new(State::default()) })
    }

    /// Registers a reaction to "the saved secrets changed".
    pub fn on_changed(&self, f: impl Fn(&AppWindow) + Send + Sync + 'static) {
        lock(&self.st).listeners.push(Arc::new(f));
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<VaultUi>();
        let me = self.clone();
        g.on_unlock(move |pw| me.unlock(pw.to_string()));
        let me = self.clone();
        g.on_setup(move |pw, confirm| me.setup(pw.to_string(), confirm.to_string()));
        let me = self.clone();
        g.on_reset(move || me.reset());
        let weak = ui.as_weak();
        g.on_ask_reset(move || {
            if let Some(ui) = weak.upgrade() {
                set_dialog(&ui, "reset");
            }
        });
        let weak = ui.as_weak();
        g.on_back_to_unlock(move || {
            if let Some(ui) = weak.upgrade() {
                set_dialog(&ui, "unlock");
            }
        });
        let me = self.clone();
        let weak = ui.as_weak();
        g.on_dismiss(move || {
            if let Some(ui) = weak.upgrade() {
                set_dialog(&ui, "");
                me.settle(&ui, false);
            }
        });
    }

    /// Reads the status; a locked vault opens the unlock dialog right away, an uninitialized one
    /// offers setup when the file holds secrets.
    pub fn init(self: &Arc<Self>) {
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(
            async move {
                let status = connection::vault_status(core.clone(), core.state::<VaultSession>()).ok().and_then(VaultStatus::parse);
                let file_secrets = if status == Some(VaultStatus::Uninitialized) {
                    let list = connection::list_connections(core.clone()).await.unwrap_or_default();
                    let values: Vec<serde_json::Value> = list.iter().filter_map(|c| serde_json::to_value(c).ok()).collect();
                    has_file_secrets(&values)
                } else {
                    false
                };
                (status, file_secrets)
            },
            move |ui, (status, file_secrets)| {
                lock(&me.st).status = status;
                match status {
                    Some(VaultStatus::Locked) => set_dialog(ui, "unlock"),
                    Some(VaultStatus::Uninitialized) if file_secrets => set_dialog(ui, "setup"),
                    _ => {}
                }
            },
        );
    }

    /// The vault holds sealed secrets right now (workspace restore asks for the password first).
    pub fn is_locked(&self) -> bool {
        lock(&self.st).status == Some(VaultStatus::Locked)
    }

    /// Before connecting a saved connection: true when the connect must wait for an unlock (opens it).
    pub fn blocks_connect(&self, ui: &AppWindow) -> bool {
        if lock(&self.st).status != Some(VaultStatus::Locked) {
            return false;
        }
        set_dialog(ui, "unlock");
        true
    }

    /// Opens the setup or unlock dialog for an action that needs the vault; `then(true)` once it is
    /// usable, `then(false)` if the user backs out.
    pub fn ensure(&self, ui: &AppWindow, setup: bool, then: impl FnOnce(&AppWindow, bool) + Send + 'static) {
        self.settle(ui, false);
        lock(&self.st).waiter = Some(Box::new(then));
        set_dialog(ui, if setup { "setup" } else { "unlock" });
    }

    fn settle(&self, ui: &AppWindow, ok: bool) {
        let w = lock(&self.st).waiter.take();
        if let Some(w) = w {
            w(ui, ok);
        }
    }

    fn fail(ui: &AppWindow, m: Msg) {
        ui.global::<VaultUi>().set_error(m);
    }

    fn unlock(self: &Arc<Self>, password: String) {
        if password.is_empty() {
            self.b.with_ui(|ui| Self::fail(ui, msg("vault_password_empty", &[])));
            return;
        }
        let core = self.b.core.clone();
        self.run(async move { connection::vault_unlock(core, password).await }, VaultStatus::Unlocked, None);
    }

    fn setup(self: &Arc<Self>, password: String, confirm: String) {
        if let Some(p) = new_password_problem(&password, &confirm) {
            let key = match p {
                NewPasswordProblem::Empty => "vault_password_empty",
                NewPasswordProblem::Short => "vault_password_short",
                NewPasswordProblem::Mismatch => "vault_password_mismatch",
            };
            self.b.with_ui(|ui| Self::fail(ui, msg(key, &[])));
            return;
        }
        let core = self.b.core.clone();
        self.run(async move { connection::vault_setup(core, password).await }, VaultStatus::Unlocked, None);
    }

    /// Destroys the vault and every sealed secret (after the destructive confirmation).
    fn reset(self: &Arc<Self>) {
        let core = self.b.core.clone();
        self.run(async move { connection::vault_reset(core).await }, VaultStatus::Uninitialized, Some("vault_reset_done"));
    }

    fn run(
        self: &Arc<Self>,
        work: impl std::future::Future<Output = Result<(), lumio_core::error::AppError>> + Send + 'static,
        next: VaultStatus,
        done_toast: Option<&'static str>,
    ) {
        self.b.with_ui(|ui| {
            let g = ui.global::<VaultUi>();
            g.set_busy(true);
            g.set_error(Msg::default());
        });
        let me = self.clone();
        self.b.run(work, move |ui, res| {
            ui.global::<VaultUi>().set_busy(false);
            match res {
                Ok(()) => {
                    lock(&me.st).status = Some(next);
                    set_dialog(ui, "");
                    let listeners = lock(&me.st).listeners.clone();
                    for l in listeners {
                        l(ui);
                    }
                    if let Some(key) = done_toast {
                        toasts::push(ui, ToastLevel::Info, msg(key, &[]));
                    }
                    me.settle(ui, true);
                }
                Err(e) => {
                    let wrong = serde_json::to_value(&e).map(|v| is_wrong_password(&v)).unwrap_or(false);
                    Self::fail(ui, if wrong { msg("vault_wrong_password", &[]) } else { error_msg(&e) });
                }
            }
        });
    }
}
