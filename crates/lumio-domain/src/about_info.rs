//! The About dialog's build facts as people read them, and as one copyable block for bug reports.
//! Port of `aboutInfo.ts`. The webview line became a UI-toolkit line: Slint renders the same on
//! every OS, so the per-OS engine name (`WebView2`/`WebKit`) no longer exists.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInfo {
    pub version: String,
    pub commit: String,
    pub build_date: String,
    /// `std::env::consts::OS` (`"windows"`, `"macos"`, `"linux"`…).
    pub os: String,
    /// `std::env::consts::ARCH` (`"x86_64"`, `"aarch64"`…).
    pub arch: String,
    /// UI toolkit and renderer, e.g. `"Slint 1.19 (femtovg)"`; `None` when unknown.
    pub ui: Option<String>,
}

/// Public repository.
pub const REPO_URL: &str = "https://github.com/LumioNGApp/lumioNG";
/// The link text, without the scheme.
pub const REPO_LABEL: &str = "github.com/LumioNGApp/lumioNG";
/// Donation pages.
pub const KOFI_URL: &str = "https://ko-fi.com/ngxxxx";
pub const SPONSOR_URL: &str = "https://github.com/sponsors/NGxxxx";

/// "Windows · x64".
pub fn platform_label(os: &str, arch: &str) -> String {
    let os = match os {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        o => o,
    };
    let arch = match arch {
        "x86_64" => "x64",
        "aarch64" => "ARM64",
        "x86" => "x86",
        a => a,
    };
    format!("{os} · {arch}")
}

/// Plain text pasted into an issue: one fact per line, untranslated (maintainers read it).
pub fn info_text(i: &AppInfo) -> String {
    [
        format!("LumioNG {}", i.version),
        format!("Build: {} ({})", i.commit, i.build_date),
        format!("Platform: {}", platform_label(&i.os, &i.arch)),
        format!("UI: {}", i.ui.as_deref().unwrap_or("unknown")),
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_labels() {
        assert_eq!(platform_label("windows", "x86_64"), "Windows · x64");
        assert_eq!(platform_label("macos", "aarch64"), "macOS · ARM64");
        assert_eq!(platform_label("freebsd", "riscv64"), "freebsd · riscv64");
    }

    #[test]
    fn repo_label_is_url_without_scheme() {
        assert_eq!(REPO_URL.strip_prefix("https://"), Some(REPO_LABEL));
    }

    #[test]
    fn copy_text_one_fact_per_line() {
        let i = AppInfo {
            version: "0.2.0".into(),
            commit: "d4ca0af".into(),
            build_date: "2026-10-15".into(),
            os: "windows".into(),
            arch: "x86_64".into(),
            ui: None,
        };
        assert_eq!(info_text(&i), "LumioNG 0.2.0\nBuild: d4ca0af (2026-10-15)\nPlatform: Windows · x64\nUI: unknown");
    }
}
