//! UI-size presets (ported from `legacy/web/src/lib/domain/uiSize.ts`). In 0.6.0 the preset set the
//! root font-size (the `rem` base); the native shell uses it the same way (`Theme.rem` in Slint).

/// One preset: its stored key and the root font-size in px.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiSize {
    pub key: &'static str,
    pub px: u32,
}

/// The prefs.json key the 0.6.0 Svelte app wrote (`stores/uiSize.svelte.ts`).
pub const PREF_KEY: &str = "ui-size";

/// Presets in ascending size order.
pub const UI_SIZES: [UiSize; 4] = [
    UiSize { key: "small", px: 14 },
    UiSize { key: "default", px: 16 },
    UiSize { key: "large", px: 18 },
    UiSize { key: "larger", px: 20 },
];

pub const DEFAULT_KEY: &str = "default";

/// Body text size in rem (`--fs: 0.8125rem` in app.css): 13px at the default preset.
pub const BODY_FONT_REM: f32 = 0.8125;

fn find(key: &str) -> Option<&'static UiSize> {
    UI_SIZES.iter().find(|s| s.key == key)
}

/// Root font-size in px for a preset key; falls back to the default preset.
pub fn ui_size_px(key: &str) -> u32 {
    find(key).unwrap_or(&UI_SIZES[1]).px
}

/// A stored value, normalized to a known key (unknown or missing → `default`).
pub fn parse(v: Option<&str>) -> &'static str {
    v.and_then(find).map_or(DEFAULT_KEY, |s| s.key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_each_preset_key_to_its_px() {
        assert_eq!(ui_size_px("small"), 14);
        assert_eq!(ui_size_px("default"), 16);
        assert_eq!(ui_size_px("large"), 18);
        assert_eq!(ui_size_px("larger"), 20);
    }

    #[test]
    fn falls_back_to_the_default_px_for_an_unknown_key() {
        assert_eq!(ui_size_px("huge"), 16);
    }

    #[test]
    fn lists_presets_in_ascending_size_order() {
        let keys: Vec<&str> = UI_SIZES.iter().map(|s| s.key).collect();
        assert_eq!(keys, ["small", "default", "large", "larger"]);
    }

    #[test]
    fn parse_normalizes_stored_values() {
        assert_eq!(parse(Some("large")), "large");
        assert_eq!(parse(Some("huge")), "default");
        assert_eq!(parse(None), "default");
        assert_eq!(PREF_KEY, "ui-size");
    }
}
