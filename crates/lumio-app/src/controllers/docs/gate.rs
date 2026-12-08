//! One pending destructive operation (port of `stores/destructiveGate.svelte.ts` +
//! `DestructiveDialog.svelte`'s texts): fetches the real count (5 s limit), picks the confirmation
//! level from the environment policy (`lumio_domain::confirm_policy`), then runs the action on
//! confirm. The action reports its own outcome (toast / its dialog), so the gate closes on confirm.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lumio_core::error::AppError;
use lumio_domain::confirm_policy::{confirm_level, describe_destructive, ConfirmLevel, DestructiveOp, DestructiveTarget};
use lumio_domain::destructive_counts::CountResult;
use lumio_domain::environment::Environment;
use slint::ComponentHandle;

use crate::bridge::{lock, Bridge};
use crate::msg::msg;
use crate::{AppWindow, GateUi};

/// Legacy `COUNT_TIMEOUT_MS`.
pub const COUNT_TIMEOUT: Duration = Duration::from_secs(5);

pub type CountFuture = Pin<Box<dyn Future<Output = Result<CountResult, AppError>> + Send>>;
/// Runs on the UI thread once confirmed.
pub type Action = Box<dyn FnOnce(&AppWindow) + Send>;

/// What the count line says (DestructiveDialog's `countLine` cases).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Coll / Db / Total: drop and truncate confirmations (collection dialogs)
pub enum CountKind {
    None,
    /// deleteMany / updateMany: "N matching documents in db.coll".
    Match,
    /// drop / truncate one collection: "db.coll holds N documents (size)".
    Coll,
    /// dropDatabase: "db holds C collections, N documents".
    Db,
    /// several collections: "N documents in total".
    Total,
}

impl CountKind {
    fn as_str(self) -> &'static str {
        match self {
            CountKind::None => "",
            CountKind::Match => "match",
            CountKind::Coll => "coll",
            CountKind::Db => "db",
            CountKind::Total => "total",
        }
    }
}

pub struct Request {
    pub op: DestructiveOp,
    pub target: DestructiveTarget,
    /// Session environment label (`""`, `dev`, `staging`, `prod`).
    pub env: String,
    /// Already-known count (e.g. a selection or a count the dialog already ran).
    pub count: Option<u64>,
    pub fetch: Option<CountFuture>,
    /// Always require typing the name (e.g. an empty filter = every document).
    pub force_type: bool,
    /// The caller's own UI already was the confirmation: run at once unless typing is required.
    pub skip_confirm: bool,
    pub undoable: bool,
    pub count_kind: CountKind,
    /// Extra line shown under the title (raw).
    pub detail: String,
}

impl Request {
    pub fn new(op: DestructiveOp, target: DestructiveTarget, env: String) -> Request {
        Request {
            op,
            target,
            env,
            count: None,
            fetch: None,
            force_type: false,
            skip_confirm: false,
            undoable: false,
            count_kind: CountKind::None,
            detail: String::new(),
        }
    }
}

/// Confirmation level of a request once its count is known (`failed`: the count could not be read).
pub fn level_for(op: DestructiveOp, env: Environment, count: Option<u64>, force_type: bool, failed: bool) -> ConfirmLevel {
    if force_type || failed {
        return ConfirmLevel::Type;
    }
    confirm_level(env, op, count)
}

struct Pending {
    req: Request,
    level: ConfirmLevel,
}

#[derive(Default)]
struct State {
    seq: u64,
    pending: Option<Pending>,
    action: Option<Action>,
}

pub struct Gate {
    b: Bridge,
    st: Mutex<State>,
}

impl Gate {
    pub fn new(b: Bridge) -> Arc<Gate> {
        Arc::new(Gate { b, st: Mutex::new(State::default()) })
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<GateUi>();
        let me = self.clone();
        g.on_confirm(move || me.confirm());
        let me = self.clone();
        g.on_cancel(move || me.cancel());
    }

    /// Asks for confirmation (after counting when `req.fetch` is set), then runs `action`.
    pub fn request(self: &Arc<Self>, mut req: Request, action: Action) {
        let env = Environment::parse(&req.env).unwrap_or_default();
        let fetch = req.fetch.take();
        let initial = level_for(req.op, env, req.count, req.force_type, false);
        if fetch.is_none() && (initial == ConfirmLevel::None || (req.skip_confirm && initial == ConfirmLevel::Confirm)) {
            self.b.with_ui(action);
            return;
        }
        let seq = {
            let mut st = lock(&self.st);
            st.seq += 1;
            let level = if initial == ConfirmLevel::None { ConfirmLevel::Confirm } else { initial };
            st.pending = Some(Pending { req, level });
            st.action = Some(action);
            st.seq
        };
        self.b.with_ui(|ui| self.push(ui, fetch.is_some(), false, None));
        let Some(fetch) = fetch else { return };
        let me = self.clone();
        self.b.run(async move { tokio::time::timeout(COUNT_TIMEOUT, fetch).await }, move |ui, res| {
            let counted = match res {
                Ok(Ok(c)) => Some(c),
                _ => None,
            };
            let run_now = {
                let mut st = lock(&me.st);
                if st.seq != seq {
                    return; // cancelled or replaced meanwhile
                }
                let Some(p) = st.pending.as_mut() else { return };
                p.req.count = counted.map(|c| c.count.max(0.0) as u64);
                p.level = level_for(p.req.op, env, p.req.count, p.req.force_type, counted.is_none());
                let run = p.level == ConfirmLevel::None || (p.req.skip_confirm && p.level == ConfirmLevel::Confirm);
                if run {
                    st.pending = None;
                    st.action.take()
                } else {
                    None
                }
            };
            if let Some(action) = run_now {
                ui.global::<GateUi>().set_open(false);
                action(ui);
                return;
            }
            me.push(ui, false, counted.is_none(), counted);
        });
    }

    fn confirm(&self) {
        let action = {
            let mut st = lock(&self.st);
            if st.pending.is_none() {
                return;
            }
            st.pending = None;
            st.action.take()
        };
        self.b.with_ui(|ui| {
            ui.global::<GateUi>().set_open(false);
            if let Some(action) = action {
                action(ui);
            }
        });
    }

    fn cancel(&self) {
        {
            let mut st = lock(&self.st);
            st.seq += 1;
            st.pending = None;
            st.action = None;
        }
        self.b.with_ui(|ui| ui.global::<GateUi>().set_open(false));
    }

    fn push(&self, ui: &AppWindow, counting: bool, failed: bool, counted: Option<CountResult>) {
        let st = lock(&self.st);
        let Some(p) = st.pending.as_ref() else { return };
        let r = &p.req;
        let d = describe_destructive(r.op, &r.target, r.count, p.level, r.undoable);
        let g = ui.global::<GateUi>();
        let counted_op = matches!(r.op, DestructiveOp::DeleteMany | DestructiveOp::UpdateMany | DestructiveOp::Truncate);
        let count_text = d.count_text.clone().unwrap_or_default();
        let action = if counted_op {
            match r.count {
                Some(1) => msg(&format!("{}_one", d.action_key), &[&count_text]),
                Some(_) => msg(&d.action_key, &[&count_text]),
                None => msg(&d.title_key, &[]),
            }
        } else {
            msg(&d.action_key, &[])
        };
        g.set_title(msg(&d.title_key, &[]));
        g.set_action(action);
        g.set_seq(st.seq as i32);
        g.set_counting(counting);
        g.set_count_failed(failed);
        g.set_count_kind(if r.count.is_some() { r.count_kind.as_str() } else { "" }.into());
        g.set_count(count_text.into());
        g.set_count_one(r.count == Some(1));
        let target = match &r.target.coll {
            Some(c) => format!("{}.{}", r.target.db, c),
            None => r.target.db.clone(),
        };
        g.set_target(target.into());
        g.set_size(lumio_domain::stats::format_bytes(counted.and_then(|c| c.bytes)).into());
        g.set_collections(counted.and_then(|c| c.collections).map_or("?".to_string(), |c| format!("{c}")).into());
        g.set_detail(r.detail.clone().into());
        g.set_irreversible(d.irreversible);
        g.set_prod(Environment::parse(&r.env) == Some(Environment::Prod));
        g.set_expected_name(d.expected_name.unwrap_or_default().into());
        g.set_open(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_count_or_forced_typing_requires_the_name() {
        use ConfirmLevel::{Confirm, Type};
        assert_eq!(level_for(DestructiveOp::DeleteMany, Environment::Dev, Some(3), false, false), Confirm);
        assert_eq!(level_for(DestructiveOp::DeleteMany, Environment::Dev, None, false, false), Type);
        assert_eq!(level_for(DestructiveOp::DeleteMany, Environment::Dev, Some(3), true, false), Type);
        assert_eq!(level_for(DestructiveOp::DeleteMany, Environment::Dev, Some(3), false, true), Type);
        assert_eq!(level_for(DestructiveOp::DeleteMany, Environment::Prod, Some(3), false, false), Type);
        assert_eq!(level_for(DestructiveOp::SetValidator, Environment::Dev, None, false, false), ConfirmLevel::None);
    }
}
