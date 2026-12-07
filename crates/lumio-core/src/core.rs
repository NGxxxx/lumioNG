//! `Core`: the app's shared backend context — managed state, folders, event sink, URL opener.
//!
//! It deliberately offers the small slice of Tauri's `AppHandle` API the services were written against
//! (`state::<T>()`, `path()`, `emit()`, `opener()`), so the logic moved out of the former Tauri commands
//! is unchanged. `AppHandle` / `State` / `Channel` below are those aliases.
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::ops::Deref;
use std::sync::Arc;

use crate::error::AppError;
use crate::events::{CoreEvent, EventSink};
use crate::paths::Paths;

/// The former `crate::core::AppHandle`: a cheap, clonable handle on the core.
pub type AppHandle = Core;
/// The former `crate::core::Channel<T>`.
pub type Channel<T> = crate::sink::Sink<T>;

/// A borrowed piece of managed state (the former `crate::core::State`).
pub struct State<'a, T>(&'a T);

impl<'a, T> State<'a, T> {
    pub fn inner(&self) -> &'a T {
        self.0
    }
}

impl<T> Deref for State<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0
    }
}

impl<'a, T> From<&'a T> for State<'a, T> {
    fn from(t: &'a T) -> Self {
        State(t)
    }
}

impl<T> Clone for State<'_, T> {
    fn clone(&self) -> Self {
        State(self.0)
    }
}

/// Opens URLs in the system browser (OIDC sign-in, links).
pub struct Opener;

impl Opener {
    pub fn open_url(&self, url: &str, _with: Option<&str>) -> Result<(), String> {
        open::that_detached(url).map_err(|e| e.to_string())
    }
}

struct Inner {
    paths: Paths,
    events: EventSink,
    states: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

#[derive(Clone)]
pub struct Core(Arc<Inner>);

impl Core {
    /// Builds the core with every piece of managed state, starts logging in `paths.log` and points the
    /// audit log at `paths.data` (same as the Tauri setup did, so the hash chain continues).
    pub fn new(paths: Paths, events: EventSink) -> Core {
        let mut states: HashMap<TypeId, Box<dyn Any + Send + Sync>> = HashMap::new();
        fn put<T: Any + Send + Sync>(m: &mut HashMap<TypeId, Box<dyn Any + Send + Sync>>, v: T) {
            m.insert(TypeId::of::<T>(), Box::new(v));
        }
        put(&mut states, crate::state::AppState::default());
        put(&mut states, crate::vault::VaultSession::default());
        put(&mut states, crate::services::atlas::AtlasState::default());
        put(&mut states, crate::services::command_log::CommandLogFile::default());
        put(&mut states, crate::services::mcp::McpServer::default());
        let core = Core(Arc::new(Inner { paths, events, states }));
        core.state::<crate::state::AppState>().audit.set_dir(core.0.paths.data.clone());
        core
    }

    /// Starts file logging in `paths.log` (process-wide; call once at startup, not in tests).
    pub fn init_logging(&self) {
        crate::logging::init(self.0.paths.log.clone());
    }

    /// Managed state of type `T`. Panics if `T` was never registered in `Core::new` (a programming error,
    /// same contract as Tauri's `state()`).
    pub fn state<T: Any + Send + Sync>(&self) -> State<'_, T> {
        let v = self
            .0
            .states
            .get(&TypeId::of::<T>())
            .and_then(|b| b.downcast_ref::<T>())
            .unwrap_or_else(|| panic!("state {} is not managed by Core", std::any::type_name::<T>()));
        State(v)
    }

    pub fn path(&self) -> &Paths {
        &self.0.paths
    }

    pub fn emit(&self, name: &str, payload: serde_json::Value) -> Result<(), AppError> {
        let _ = self.0.events.send(CoreEvent { name: name.to_string(), payload });
        Ok(())
    }

    pub fn opener(&self) -> Opener {
        Opener
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("lumio-core-{tag}-{}-{}", std::process::id(), crate::util::now_ms()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn every_managed_state_is_reachable() {
        let core = Core::new(Paths::rooted_at(&temp_root("states")), crate::sink::Sink::noop());
        let _ = core.state::<crate::state::AppState>();
        let _ = core.state::<crate::vault::VaultSession>();
        let _ = core.state::<crate::services::atlas::AtlasState>();
        let _ = core.state::<crate::services::command_log::CommandLogFile>();
        let _ = core.state::<crate::services::mcp::McpServer>();
    }

    #[test]
    fn emit_reaches_the_event_sink_with_name_and_payload() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        let core = Core::new(Paths::rooted_at(&temp_root("emit")), crate::sink::Sink::new(move |e| g.lock().unwrap().push(e)));
        core.emit("csfle-decrypt-ok", serde_json::json!({ "sessionId": "s" })).unwrap();
        assert_eq!(
            *got.lock().unwrap(),
            vec![CoreEvent { name: "csfle-decrypt-ok".into(), payload: serde_json::json!({ "sessionId": "s" }) }]
        );
    }
}
