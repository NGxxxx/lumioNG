//! UI language: Slint bundled translations (`crates/lumio-ui/po/<lang>/LC_MESSAGES/lumio-ui.po`, compiled in by
//! lumio-ui's `build.rs`). English is the source language of every `@tr(...)`, so it needs no catalog.
//!
//! The 0.6.0 choice lived in the webview's localStorage and cannot be read, so the start-up language
//! comes from the OS locale (roadmap compatibility contract, item 6).

pub mod catalog;
#[cfg(test)]
pub(crate) mod po_gen;

/// Maps an OS locale (`vi_VN.UTF-8`, `vi-VN`, `en_US`, …) to a shipped language: `vi*` → `vi`, else `en`.
pub fn language_for_locale(locale: Option<&str>) -> &'static str {
    let Some(locale) = locale else { return "en" };
    let base = locale.trim().split(['-', '_', '.', '@']).next().unwrap_or_default();
    if base.eq_ignore_ascii_case("vi") {
        "vi"
    } else {
        "en"
    }
}

/// The language for the current OS locale.
pub fn os_language() -> &'static str {
    language_for_locale(sys_locale::get_locale().as_deref())
}

/// Switches every `@tr` string to `lang` live. Must be called after the first component exists.
pub fn select(lang: &str) -> Result<(), slint::SelectBundledTranslationError> {
    slint::select_bundled_translation(lang)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vietnamese_locales_select_vi() {
        for l in ["vi", "vi_VN", "vi_VN.UTF-8", "vi-VN", "VI_vn", "vi@latin"] {
            assert_eq!(language_for_locale(Some(l)), "vi", "{l}");
        }
    }

    #[test]
    fn other_or_missing_locales_select_en() {
        for l in ["en_US.UTF-8", "fr-FR", "C", "POSIX", "", "video"] {
            assert_eq!(language_for_locale(Some(l)), "en", "{l}");
        }
        assert_eq!(language_for_locale(None), "en");
    }
}
