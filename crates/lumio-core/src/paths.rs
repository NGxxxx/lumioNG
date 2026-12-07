//! Where the app keeps its files. Resolves to the same folders the Tauri builds (≤ 0.6.0) used with the
//! identifier `LumioNG`, so an upgrade keeps connections, prefs, saved queries and the audit chain.
use std::path::{Path, PathBuf};

use crate::error::AppError;

pub const APP_IDENTIFIER: &str = "LumioNG";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub config: PathBuf,
    pub data: PathBuf,
    pub log: PathBuf,
}

impl Paths {
    /// OS folders for `id`, laid out as Tauri 2's `app_config_dir` / `app_data_dir` / `app_log_dir`.
    pub fn for_identifier(id: &str) -> Result<Paths, AppError> {
        let missing = |what: &str| AppError::Io(format!("no {what} directory on this system"));
        let config = dirs::config_dir().ok_or_else(|| missing("config"))?.join(id);
        let data = dirs::data_dir().ok_or_else(|| missing("data"))?.join(id);
        #[cfg(target_os = "macos")]
        let log = dirs::home_dir().ok_or_else(|| missing("home"))?.join("Library/Logs").join(id);
        #[cfg(not(target_os = "macos"))]
        let log = dirs::data_local_dir().ok_or_else(|| missing("local data"))?.join(id).join("logs");
        Ok(Paths { config, data, log })
    }

    /// Everything under one root (tests, portable runs).
    pub fn rooted_at(root: &Path) -> Paths {
        Paths { config: root.join("config"), data: root.join("data"), log: root.join("log") }
    }

    // Same names as Tauri's PathResolver, so code moved from the Tauri commands reads unchanged.
    pub fn app_config_dir(&self) -> Result<PathBuf, AppError> {
        Ok(self.config.clone())
    }
    pub fn app_data_dir(&self) -> Result<PathBuf, AppError> {
        Ok(self.data.clone())
    }
    pub fn app_log_dir(&self) -> Result<PathBuf, AppError> {
        Ok(self.log.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rooted_at_uses_three_subdirs() {
        let p = Paths::rooted_at(Path::new("/r"));
        assert_eq!(p.config, PathBuf::from("/r/config"));
        assert_eq!(p.data, PathBuf::from("/r/data"));
        assert_eq!(p.log, PathBuf::from("/r/log"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn matches_tauri_layout_on_linux() {
        let p = Paths::for_identifier("LumioNG").unwrap();
        assert_eq!(p.config, dirs::config_dir().unwrap().join("LumioNG"));
        assert_eq!(p.data, dirs::data_dir().unwrap().join("LumioNG"));
        assert_eq!(p.log, dirs::data_local_dir().unwrap().join("LumioNG/logs"));
    }
}
