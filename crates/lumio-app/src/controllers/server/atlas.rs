//! Atlas browser, a folding section of the Welcome pane (port of `atlasBrowser.svelte.ts` + `AtlasBrowser.svelte`): sign in with an
//! Atlas Service Account (secret stored by the core in the keychain or the vault, never in prefs),
//! list projects and their clusters, and "Use" a cluster: the session manager opens a new
//! connection with its connection string. The client id is kept under the 0.6.0 prefs key.

use std::sync::{Arc, Mutex};

use lumio_core::atlas::{AtlasCluster, AtlasProject};
use lumio_core::services::atlas::{atlas_forget_credentials, atlas_has_credentials, atlas_list_clusters, atlas_list_projects, atlas_save_credentials, AtlasState};
use lumio_core::vault::VaultSession;
use slint::{ComponentHandle, ModelRc, VecModel};

use super::host::row;
use crate::bridge::{lock, Bridge};
use crate::msg::{error_msg, msg};
use crate::prefs::Prefs;
use crate::{AppWindow, AtlasUi, ConnUi, Msg, TableRow};

const CLIENT_ID_KEY: &str = "atlas-client-id";

/// The connection string a cluster offers (SRV preferred), or `None` while paused / not ready.
pub fn cluster_uri(c: &AtlasCluster) -> Option<String> {
    c.srv.clone().or_else(|| c.standard.clone())
}

#[derive(Default)]
struct State {
    has_secret: bool,
    projects: Vec<AtlasProject>,
    project: Option<usize>,
    clusters: Vec<AtlasCluster>,
    loading: bool,
    error: Option<Msg>,
    info: Option<Msg>,
    loaded: bool,
}

pub struct Atlas {
    b: Bridge,
    prefs: Arc<Prefs>,
    st: Mutex<State>,
}

impl Atlas {
    pub fn new(b: Bridge, prefs: Arc<Prefs>) -> Arc<Atlas> {
        Arc::new(Atlas { b, prefs, st: Mutex::new(State::default()) })
    }

    fn client_id(&self) -> String {
        self.prefs.get(CLIENT_ID_KEY).unwrap_or_default()
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<AtlasUi>();
        g.set_client_id(self.client_id().into());
        let me = self.clone();
        g.on_shown(move || {
            me.show();
            me.b.with_ui(|ui| me.push(ui));
        });
        let me = self.clone();
        g.on_sign_in(move || me.sign_in());
        let me = self.clone();
        g.on_forget(move || {
            let id = me.client_id();
            let core = me.b.core.clone();
            let _ = atlas_forget_credentials(core.clone(), core.state::<VaultSession>(), core.state::<AtlasState>(), id);
            {
                let mut st = lock(&me.st);
                *st = State { loaded: true, ..State::default() };
            }
            me.b.with_ui(|ui| me.push(ui));
        });
        let me = self.clone();
        g.on_refresh(move || me.load_projects());
        let me = self.clone();
        g.on_select_project(move |i| me.select_project(i));
        let me = self.clone();
        g.on_use_cluster(move |r| {
            if let (Some(ui), Ok(r)) = (me.b.ui.upgrade(), usize::try_from(r)) {
                me.use_cluster(&ui, r);
            }
        });
    }

    /// First time the section opens: lists the projects when a secret is stored.
    pub fn show(self: &Arc<Self>) {
        let first = !std::mem::replace(&mut lock(&self.st).loaded, true);
        if !first {
            return;
        }
        let id = self.client_id();
        let core = self.b.core.clone();
        let has = !id.is_empty() && atlas_has_credentials(core.clone(), core.state::<VaultSession>(), id).unwrap_or(false);
        lock(&self.st).has_secret = has;
        if has {
            self.load_projects();
        }
    }

    fn sign_in(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<AtlasUi>();
        let id = g.get_client_id().trim().to_string();
        let secret = g.get_secret().to_string();
        if id.is_empty() {
            return;
        }
        self.prefs.set(CLIENT_ID_KEY, &id);
        if secret.is_empty() {
            // Already stored: just list.
            self.load_projects();
            return;
        }
        {
            let mut st = lock(&self.st);
            st.loading = true;
            st.error = None;
            st.info = None;
        }
        self.push(&ui);
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(
            async move { atlas_save_credentials(core.clone(), core.state::<VaultSession>(), core.state::<AtlasState>(), id, secret, None).await },
            move |ui, res| {
                ui.global::<AtlasUi>().set_secret("".into());
                {
                    let mut st = lock(&me.st);
                    st.loading = false;
                    match res {
                        Ok(place) => {
                            st.has_secret = true;
                            st.info = Some(msg(if place == "keychain" { "atlas_stored_keychain" } else { "atlas_stored_vault" }, &[]));
                        }
                        Err(lumio_core::error::AppError::Vault(_)) => st.error = Some(msg("atlas_vault_refused", &[])),
                        Err(e) => st.error = Some(error_msg(&e)),
                    }
                }
                me.push(ui);
                if lock(&me.st).has_secret {
                    me.load_projects();
                }
            },
        );
    }

    fn load_projects(self: &Arc<Self>) {
        let id = self.client_id();
        if id.is_empty() {
            return;
        }
        {
            let mut st = lock(&self.st);
            st.loading = true;
            st.error = None;
        }
        self.b.with_ui(|ui| self.push(ui));
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(async move { atlas_list_projects(core.clone(), core.state::<VaultSession>(), core.state::<AtlasState>(), id, None).await }, move |ui, res| {
            {
                let mut st = lock(&me.st);
                st.loading = false;
                match res {
                    Ok(p) => {
                        st.projects = p;
                        st.project = None;
                        st.clusters.clear();
                    }
                    Err(e) => st.error = Some(error_msg(&e)),
                }
            }
            me.push(ui);
        });
    }

    fn select_project(self: &Arc<Self>, i: i32) {
        let Some(group) = usize::try_from(i).ok().and_then(|i| lock(&self.st).projects.get(i).map(|p| p.id.clone())) else { return };
        {
            let mut st = lock(&self.st);
            st.project = usize::try_from(i).ok();
            st.loading = true;
            st.clusters.clear();
            st.error = None;
        }
        self.b.with_ui(|ui| self.push(ui));
        let id = self.client_id();
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(
            async move { atlas_list_clusters(core.clone(), core.state::<VaultSession>(), core.state::<AtlasState>(), id, group, None).await },
            move |ui, res| {
                {
                    let mut st = lock(&me.st);
                    st.loading = false;
                    match res {
                        Ok(c) => st.clusters = c,
                        Err(e) => st.error = Some(error_msg(&e)),
                    }
                }
                me.push(ui);
            },
        );
    }

    /// "Use" on cluster row `r`: a new connection in the session manager, prefilled with its URI.
    pub fn use_cluster(&self, ui: &AppWindow, r: usize) {
        let Some(uri) = lock(&self.st).clusters.get(r).and_then(cluster_uri) else { return };
        let c = ui.global::<ConnUi>();
        c.set_manager_open(true);
        c.invoke_new_connection();
        c.invoke_apply_uri(uri.into());
    }

    pub fn push(&self, ui: &AppWindow) {
        let g = ui.global::<AtlasUi>();
        let st = lock(&self.st);
        g.set_has_secret(st.has_secret);
        g.set_loading(st.loading);
        g.set_error(st.error.clone().unwrap_or_default());
        g.set_info(st.info.clone().unwrap_or_default());
        let projects: Vec<TableRow> = st.projects.iter().map(|p| row(vec![p.name.clone()], false, false, false)).collect();
        g.set_projects(ModelRc::new(VecModel::from(projects)));
        g.set_project(st.project.map_or(-1, |i| i as i32));
        let clusters: Vec<TableRow> = st
            .clusters
            .iter()
            .map(|c| {
                let uri = cluster_uri(c);
                row(vec![c.name.clone(), format!("{} · {}", c.state, c.mongo_version), uri.clone().unwrap_or_else(|| "—".into())], false, false, uri.is_some())
            })
            .collect();
        g.set_clusters(ModelRc::new(VecModel::from(clusters)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clusters_prefer_the_srv_string_and_paused_ones_have_none() {
        let mut c = AtlasCluster {
            name: "c0".into(),
            state: "IDLE".into(),
            cluster_type: "REPLICASET".into(),
            mongo_version: "8.0".into(),
            srv: Some("mongodb+srv://c0.x.mongodb.net".into()),
            standard: Some("mongodb://a,b".into()),
            private_srv: None,
        };
        assert_eq!(cluster_uri(&c).as_deref(), Some("mongodb+srv://c0.x.mongodb.net"));
        c.srv = None;
        assert_eq!(cluster_uri(&c).as_deref(), Some("mongodb://a,b"));
        c.standard = None;
        assert_eq!(cluster_uri(&c), None);
    }
}
