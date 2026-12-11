//! UI preferences (`prefs.json`, shared with 0.6.0 — same file, same keys; port of `prefs.svelte.ts`):
//! read once at start-up, writes land in memory at once and
//! are saved by a single writer task (so two quick changes cannot reach the disk out of order). A
//! write only signals the task, which copies the map once per burst of changes, off the UI thread.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use lumio_core::services::prefs::{prefs_load, prefs_save};
use lumio_core::Core;
use tokio::sync::mpsc;

type Map = HashMap<String, String>;

pub struct Prefs {
    map: Arc<Mutex<Map>>,
    /// `prefs.json` could not be read: saving would replace it with a partial map, so never save.
    load_failed: bool,
    /// Bumped (under the map lock) on every change to save; `saved` is the last generation written
    /// to disk.
    changed: Arc<AtomicU64>,
    saved: Arc<AtomicU64>,
    /// "Something changed": the writer saves the map as it is then.
    tx: mpsc::UnboundedSender<()>,
}

impl Prefs {
    /// Loads `prefs.json` (blocking the caller briefly, before the window exists, so the saved theme
    /// applies to the first frame) and starts the writer task on `rt`.
    pub fn load(rt: &tokio::runtime::Runtime, core: &Core) -> Arc<Prefs> {
        let (map, load_failed) = match rt.block_on(prefs_load(core.clone())) {
            Ok(m) => (m, false),
            Err(e) => {
                eprintln!("prefs.json could not be loaded; settings will not be saved this session: {e}");
                (Map::new(), true)
            }
        };
        let (tx, mut rx) = mpsc::unbounded_channel::<()>();
        let saved = Arc::new(AtomicU64::new(0));
        let changed = Arc::new(AtomicU64::new(0));
        let map = Arc::new(Mutex::new(map));
        {
            let (core, saved, changed, map) = (core.clone(), saved.clone(), changed.clone(), map.clone());
            rt.spawn(async move {
                while rx.recv().await.is_some() {
                    while rx.try_recv().is_ok() {} // one save covers every change so far
                    let (generation, snapshot) = {
                        let map = map.lock().unwrap_or_else(|e| e.into_inner());
                        (changed.load(Ordering::SeqCst), map.clone())
                    };
                    match prefs_save(core.clone(), snapshot).await {
                        Ok(()) => {
                            saved.fetch_max(generation, Ordering::SeqCst);
                        }
                        Err(e) => eprintln!("prefs.json save failed: {e}"),
                    }
                }
            });
        }
        Arc::new(Prefs { map, load_failed, changed, saved, tx })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Map> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get(&self, key: &str) -> Option<String> {
        self.lock().get(key).cloned()
    }

    /// Names of the stored settings (the diagnostics bundle lists names only, never values).
    pub fn keys(&self) -> Vec<String> {
        self.lock().keys().cloned().collect()
    }

    /// Stores `value` and schedules a save; an unchanged value does not rewrite the file.
    pub fn set(&self, key: &str, value: &str) {
        {
            let mut map = self.lock();
            if map.get(key).map(String::as_str) == Some(value) {
                return;
            }
            map.insert(key.to_owned(), value.to_owned());
            if self.load_failed {
                return;
            }
            self.changed.fetch_add(1, Ordering::SeqCst);
        }
        let _ = self.tx.send(());
    }

    /// Replaces every stored setting with `entries` and schedules a save (View › Reset to default,
    /// Tools › Import settings). An explicit replace also saves when `prefs.json` could not be read
    /// at start-up.
    pub fn replace_all(&self, entries: Map) {
        {
            let mut map = self.lock();
            *map = entries;
            self.changed.fetch_add(1, Ordering::SeqCst);
        }
        let _ = self.tx.send(());
    }

    /// Waits (briefly) until every change is on disk. Called once after the event loop ends, before the
    /// runtime is dropped and the writer task with it. Waiting for the writer instead of writing here
    /// keeps a single writer, so an older snapshot can never land after a newer one.
    pub fn flush(&self) {
        if self.load_failed && self.changed.load(Ordering::SeqCst) == 0 {
            return;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while self.saved.load(Ordering::SeqCst) < self.changed.load(Ordering::SeqCst) {
            if std::time::Instant::now() >= deadline {
                eprintln!("prefs.json: the last change may not have been saved");
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumio_core::{Paths, Sink};

    fn temp_core(name: &str) -> (Core, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("lumio-app-prefs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths::rooted_at(&root);
        let config = paths.app_config_dir().unwrap();
        std::fs::create_dir_all(&config).unwrap();
        (Core::new(paths, Sink::new(|_| {})), config)
    }

    #[test]
    fn keeps_unknown_keys_and_saves_changes_on_flush() {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let (core, config) = temp_core("roundtrip");
        std::fs::write(config.join("prefs.json"), r#"{"theme":"latte","grid-layout:x":"{}"}"#).unwrap();
        let prefs = Prefs::load(&rt, &core);
        assert_eq!(prefs.get("theme").as_deref(), Some("latte"));
        prefs.set("theme", "mocha");
        prefs.set("ui-size", "large");
        prefs.flush();
        let saved: Map = serde_json::from_str(&std::fs::read_to_string(config.join("prefs.json")).unwrap()).unwrap();
        assert_eq!(saved.get("theme").map(String::as_str), Some("mocha"));
        assert_eq!(saved.get("ui-size").map(String::as_str), Some("large"));
        assert_eq!(saved.get("grid-layout:x").map(String::as_str), Some("{}"));
        let _ = std::fs::remove_dir_all(config.parent().unwrap());
    }

    #[test]
    fn replace_all_drops_every_old_key_and_saves() {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let (core, config) = temp_core("replace");
        std::fs::write(config.join("prefs.json"), r#"{"theme":"latte","grid-density":"compact"}"#).unwrap();
        let prefs = Prefs::load(&rt, &core);
        prefs.replace_all(Map::from([("__migrated_v1".to_string(), "1".to_string())]));
        assert_eq!(prefs.get("theme"), None);
        prefs.flush();
        let saved: Map = serde_json::from_str(&std::fs::read_to_string(config.join("prefs.json")).unwrap()).unwrap();
        assert_eq!(saved, Map::from([("__migrated_v1".to_string(), "1".to_string())]));
        let _ = std::fs::remove_dir_all(config.parent().unwrap());
    }

    #[test]
    fn a_burst_of_changes_ends_on_disk_as_the_latest_values() {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let (core, config) = temp_core("burst");
        std::fs::write(config.join("prefs.json"), "{}").unwrap();
        let prefs = Prefs::load(&rt, &core);
        for i in 0..500 {
            prefs.set("n", &i.to_string());
            prefs.set(&format!("k{}", i % 7), &i.to_string());
        }
        prefs.flush();
        assert_eq!(prefs.saved.load(Ordering::SeqCst), prefs.changed.load(Ordering::SeqCst));
        let saved: Map = serde_json::from_str(&std::fs::read_to_string(config.join("prefs.json")).unwrap()).unwrap();
        assert_eq!(saved.get("n").map(String::as_str), Some("499"));
        assert_eq!(saved.get("k0").map(String::as_str), Some("497"));
        assert_eq!(saved.len(), 8);
        let _ = std::fs::remove_dir_all(config.parent().unwrap());
    }

    #[test]
    fn an_unchanged_value_schedules_no_save() {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let (core, config) = temp_core("unchanged");
        std::fs::write(config.join("prefs.json"), r#"{"theme":"latte"}"#).unwrap();
        let prefs = Prefs::load(&rt, &core);
        prefs.set("theme", "latte");
        assert_eq!(prefs.changed.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(config.parent().unwrap());
    }
}
