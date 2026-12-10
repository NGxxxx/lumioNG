//! Colour tokens for the two themes and the BSON display colours.
//!
//! Ported from `legacy/web/src/app.css` (the palette primitives and the app tokens that reference them)
//! and `legacy/web/src/lib/domain/theme.ts` (badge / pill / value colours). Both themes override only
//! the primitives; every app token is derived from them, exactly like the CSS did.

/// An sRGB colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    /// `0xRRGGBB`.
    pub const fn hex(v: u32) -> Rgb {
        Rgb { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 }
    }

    /// `#rrggbb`.
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    /// CSS `color-mix(in srgb, self p, other)` with `p` in 0..=1 (rounded like the 0.6.0 contrast test).
    pub fn mix(self, p: f64, other: Rgb) -> Rgb {
        let ch = |x: u8, y: u8| (f64::from(x) * p + f64::from(y) * (1.0 - p)).round().clamp(0.0, 255.0) as u8;
        Rgb { r: ch(self.r, other.r), g: ch(self.g, other.g), b: ch(self.b, other.b) }
    }

    /// WCAG relative luminance.
    pub fn luminance(self) -> f64 {
        let lin = |c: u8| {
            let c = f64::from(c) / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }
}

/// WCAG contrast ratio between two colours (1..=21).
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (la, lb) = (a.luminance(), b.luminance());
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// The palette primitives (`--c-<name>` in app.css).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hue {
    Rosewater,
    Flamingo,
    Pink,
    Mauve,
    Red,
    Maroon,
    Peach,
    Yellow,
    Green,
    Teal,
    Sky,
    Sapphire,
    Blue,
    Lavender,
    Text,
    Subtext1,
    Subtext0,
    Overlay2,
    Overlay1,
    Overlay0,
    Surface2,
    Surface1,
    Surface0,
    Base,
    Mantle,
    Crust,
}

impl Hue {
    pub const ALL: [Hue; 26] = [
        Hue::Rosewater,
        Hue::Flamingo,
        Hue::Pink,
        Hue::Mauve,
        Hue::Red,
        Hue::Maroon,
        Hue::Peach,
        Hue::Yellow,
        Hue::Green,
        Hue::Teal,
        Hue::Sky,
        Hue::Sapphire,
        Hue::Blue,
        Hue::Lavender,
        Hue::Text,
        Hue::Subtext1,
        Hue::Subtext0,
        Hue::Overlay2,
        Hue::Overlay1,
        Hue::Overlay0,
        Hue::Surface2,
        Hue::Surface1,
        Hue::Surface0,
        Hue::Base,
        Hue::Mantle,
        Hue::Crust,
    ];

    /// The CSS custom property name without the leading `--` (e.g. `c-subtext0`).
    pub fn css_name(self) -> &'static str {
        match self {
            Hue::Rosewater => "c-rosewater",
            Hue::Flamingo => "c-flamingo",
            Hue::Pink => "c-pink",
            Hue::Mauve => "c-mauve",
            Hue::Red => "c-red",
            Hue::Maroon => "c-maroon",
            Hue::Peach => "c-peach",
            Hue::Yellow => "c-yellow",
            Hue::Green => "c-green",
            Hue::Teal => "c-teal",
            Hue::Sky => "c-sky",
            Hue::Sapphire => "c-sapphire",
            Hue::Blue => "c-blue",
            Hue::Lavender => "c-lavender",
            Hue::Text => "c-text",
            Hue::Subtext1 => "c-subtext1",
            Hue::Subtext0 => "c-subtext0",
            Hue::Overlay2 => "c-overlay2",
            Hue::Overlay1 => "c-overlay1",
            Hue::Overlay0 => "c-overlay0",
            Hue::Surface2 => "c-surface2",
            Hue::Surface1 => "c-surface1",
            Hue::Surface0 => "c-surface0",
            Hue::Base => "c-base",
            Hue::Mantle => "c-mantle",
            Hue::Crust => "c-crust",
        }
    }
}

/// One theme's primitives plus the few raw values app.css sets per theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    /// Indexed like [`Hue::ALL`].
    pub hues: [Rgb; 26],
    /// `--on-accent`: text drawn on the accent colour.
    pub on_accent: Rgb,
    /// `--popover`: floating surfaces (menus, popovers, dialogs).
    pub popover: Rgb,
    /// `--backdrop`: the modal backdrop colour and its alpha.
    pub backdrop: (Rgb, f32),
    /// `--text-selection`: percent of the accent over the base.
    pub text_selection: u8,
    /// `--border` (and, mixed into the base, the cell / row rules). 0.6.0 used `--c-surface0`; raised
    /// for visibility in r457 (separators, not component boundaries: those use `surface1`).
    pub border: Rgb,
}

impl Palette {
    pub fn get(&self, hue: Hue) -> Rgb {
        self.hues[hue as usize]
    }
}

/// `:root` in app.css (light, theme key `latte`). Primitives marked r457 were raised to WCAG AA
/// (same hue, darker): text 4.5:1 and UI components 3:1 on the panel, app background and popover.
pub const LIGHT: Palette = Palette {
    hues: [
        Rgb::hex(0xd4776b), // rosewater
        Rgb::hex(0xd86a6a), // flamingo
        Rgb::hex(0xa94384), // pink (r457, 0.6.0 #c94f9c)
        Rgb::hex(0x7053d1), // mauve (r457, 0.6.0 #7c5ce6)
        Rgb::hex(0xc0323a), // red
        Rgb::hex(0xc9393e), // maroon
        Rgb::hex(0xa45316), // peach (r457, 0.6.0 #d06a1c)
        Rgb::hex(0x8b6200), // yellow (r457, 0.6.0 #b07c00)
        Rgb::hex(0x186f4b), // green
        Rgb::hex(0x0c766a), // teal (r457, 0.6.0 #0f8f80)
        Rgb::hex(0x0b82ba), // sky
        Rgb::hex(0x0a76a0), // sapphire
        Rgb::hex(0x575ad5), // blue (r457, 0.6.0 #5b5fe0)
        Rgb::hex(0x6469bf), // lavender (r457, 0.6.0 #7b80ea)
        Rgb::hex(0x1a1b1e), // text
        Rgb::hex(0x3b3e45), // subtext1
        Rgb::hex(0x585b63), // subtext0
        Rgb::hex(0x64676e), // overlay2
        Rgb::hex(0x696b72), // overlay1 (r457, 0.6.0 #6b6e75)
        Rgb::hex(0x6f7176), // overlay0 (r457, 0.6.0 #86898f)
        Rgb::hex(0xcfd0d5), // surface2
        Rgb::hex(0x8e8e91), // surface1 (r457, 0.6.0 #e0e1e5)
        Rgb::hex(0xebebee), // surface0
        Rgb::hex(0xffffff), // base
        Rgb::hex(0xf6f6f7), // mantle
        Rgb::hex(0xeeeef0), // crust
    ],
    on_accent: Rgb::hex(0xffffff),
    popover: Rgb::hex(0xffffff),
    backdrop: (Rgb::hex(0x0a0b0d), 0.32),
    text_selection: 26,
    border: Rgb::hex(0xd4d4d7),
};

/// `:root[data-theme="mocha"]` in app.css (dark, the default theme); r457 raised the marked primitives
/// (lighter) like the light theme's.
pub const DARK: Palette = Palette {
    hues: [
        Rgb::hex(0xf0a99d), // rosewater
        Rgb::hex(0xec9a9a), // flamingo
        Rgb::hex(0xf09ac8), // pink
        Rgb::hex(0xc3b5ff), // mauve
        Rgb::hex(0xeb6a6a), // red
        Rgb::hex(0xf08a8a), // maroon
        Rgb::hex(0xf2b36f), // peach
        Rgb::hex(0xe2b341), // yellow
        Rgb::hex(0x4fc28f), // green
        Rgb::hex(0x6fd3e0), // teal
        Rgb::hex(0x8fc7ff), // sky
        Rgb::hex(0x5aa9e6), // sapphire
        Rgb::hex(0x8b8ff8), // blue
        Rgb::hex(0xb4b8ff), // lavender
        Rgb::hex(0xedeef0), // text
        Rgb::hex(0xc9ccd1), // subtext1
        Rgb::hex(0xa4a9b2), // subtext0
        Rgb::hex(0x8d929a), // overlay2
        Rgb::hex(0x848991), // overlay1 (r457, 0.6.0 #7c818a)
        Rgb::hex(0x7c8085), // overlay0 (r457, 0.6.0 #64686f)
        Rgb::hex(0x34363c), // surface2
        Rgb::hex(0x626468), // surface1 (r457, 0.6.0 #2a2c32)
        Rgb::hex(0x1f2125), // surface0
        Rgb::hex(0x111214), // base
        Rgb::hex(0x0b0c0e), // mantle
        Rgb::hex(0x070809), // crust
    ],
    on_accent: Rgb::hex(0x0b0c0e),
    popover: Rgb::hex(0x16171a),
    backdrop: (Rgb::hex(0x050608), 0.62),
    text_selection: 38,
    border: Rgb::hex(0x35373a),
};

/// The saved theme (prefs.json key [`ThemeKey::PREF_KEY`], values kept from 0.6.0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeKey {
    /// Light.
    Latte,
    /// Dark (default).
    Mocha,
}

impl ThemeKey {
    /// The prefs.json key the 0.6.0 Svelte app wrote (`stores/theme.svelte.ts`).
    pub const PREF_KEY: &'static str = "theme";
    pub const DEFAULT: ThemeKey = ThemeKey::Mocha;

    /// A stored value; anything but `latte` / `mocha` falls back to the default.
    pub fn parse(v: Option<&str>) -> ThemeKey {
        match v {
            Some("latte") => ThemeKey::Latte,
            Some("mocha") => ThemeKey::Mocha,
            _ => ThemeKey::DEFAULT,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ThemeKey::Latte => "latte",
            ThemeKey::Mocha => "mocha",
        }
    }

    pub fn is_dark(self) -> bool {
        self == ThemeKey::Mocha
    }

    pub fn palette(self) -> &'static Palette {
        match self {
            ThemeKey::Latte => &LIGHT,
            ThemeKey::Mocha => &DARK,
        }
    }
}

/// A colour expressed against the palette, as theme.ts returned CSS (`var(--c-x)` or a base tint).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorRef {
    /// `var(--c-<hue>)`.
    Hue(Hue),
    /// `color-mix(in srgb, var(--c-<hue>) <pct>%, var(--c-base))`.
    Tint(Hue, u8),
}

impl ColorRef {
    pub fn resolve(self, p: &Palette) -> Rgb {
        match self {
            ColorRef::Hue(h) => p.get(h),
            ColorRef::Tint(h, pct) => p.get(h).mix(f64::from(pct) / 100.0, p.get(Hue::Base)),
        }
    }
}

/// A foreground/background pair (badges, pills).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Swatch {
    pub color: ColorRef,
    pub bg: ColorRef,
}

const NEUTRAL: Swatch = Swatch { color: ColorRef::Hue(Hue::Subtext0), bg: ColorRef::Hue(Hue::Surface0) };

const fn tinted(h: Hue, pct: u8) -> Swatch {
    Swatch { color: ColorRef::Hue(h), bg: ColorRef::Tint(h, pct) }
}

/// Badge colours for a BSON type name (the `BsonType` strings of the 0.6.0 `extjson` module, e.g.
/// `objectId`, `int`); unknown/unmapped → neutral.
pub fn bson_type_badge(bson_type: &str) -> Swatch {
    match bson_type {
        "objectId" | "object" => tinted(Hue::Mauve, 12),
        "string" => tinted(Hue::Green, 12),
        "double" | "int" | "long" | "decimal" => tinted(Hue::Blue, 12),
        "array" | "binary" => tinted(Hue::Peach, 12),
        "bool" => tinted(Hue::Pink, 12),
        "date" => tinted(Hue::Teal, 12),
        _ => NEUTRAL,
    }
}

/// Pill colours for common status values; unknown → neutral.
pub fn status_pill(value: &str) -> Swatch {
    match value {
        "paid" => tinted(Hue::Green, 14),
        "pending" => tinted(Hue::Yellow, 14),
        "shipped" => tinted(Hue::Blue, 14),
        "cancelled" => tinted(Hue::Red, 10),
        _ => NEUTRAL, // includes "refunded"
    }
}

/// Token kinds of JSON / mongosh text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    String,
    Number,
    Bool,
    ObjectId,
    Date,
    Null,
    Key,
    Func,
    Brace,
    Op,
}

/// Colour of a JSON/mongosh value token kind.
pub fn json_value_color(kind: ValueKind) -> ColorRef {
    ColorRef::Hue(match kind {
        ValueKind::String => Hue::Green,
        ValueKind::Number => Hue::Blue,
        ValueKind::Bool => Hue::Pink,
        ValueKind::ObjectId => Hue::Mauve,
        ValueKind::Date => Hue::Teal,
        ValueKind::Null => Hue::Overlay0,
        ValueKind::Key => Hue::Mauve,
        ValueKind::Func => Hue::Teal,
        ValueKind::Brace => Hue::Lavender,
        ValueKind::Op => Hue::Sapphire,
    })
}

/// The colour kind of a BSON type name, or `None` when it has no dedicated colour.
pub fn bson_value_kind(bson_type: &str) -> Option<ValueKind> {
    Some(match bson_type {
        "string" => ValueKind::String,
        "int" | "long" | "double" | "decimal" => ValueKind::Number,
        "bool" => ValueKind::Bool,
        "objectId" => ValueKind::ObjectId,
        "date" => ValueKind::Date,
        "null" => ValueKind::Null,
        _ => return None,
    })
}

/// The app tokens of app.css (`--bg`, `--panel`, …) resolved for one palette. Only the tokens the
/// native shell uses so far; add more from app.css as screens are ported.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tokens {
    pub bg: Rgb,
    pub panel: Rgb,
    pub app_bg: Rgb,
    pub border: Rgb,
    pub fg: Rgb,
    pub muted: Rgb,
    pub accent: Rgb,
    pub on_accent: Rgb,
    pub popover: Rgb,
    pub hover: Rgb,
    pub selected: Rgb,
    pub row_hover: Rgb,
    pub menu_hover: Rgb,
    pub tab_active_border: Rgb,
    pub tab_inactive_bg: Rgb,
    pub th_fg: Rgb,
    pub cell_border: Rgb,
    pub link: Rgb,
    pub error: Rgb,
    pub error_bg: Rgb,
    pub ok_fg: Rgb,
    pub ok_bg: Rgb,
    pub warn_fg: Rgb,
    pub warn_bg: Rgb,
    pub focus_ring: Rgb,
    pub placeholder: Rgb,
    pub backdrop: (Rgb, f32),
    pub tab_active_fg: Rgb,
    pub row_selected: Rgb,
    pub text_selection: Rgb,
    pub row_divider: Rgb,
    pub text_strong: Rgb,
    pub danger: Rgb,
    pub warn: Rgb,
    pub run: Rgb,
    pub run_hover: Rgb,
    // Primitives used directly by the 0.6.0 components (`var(--c-subtext1)`…).
    pub subtext1: Rgb,
    pub overlay2: Rgb,
    pub overlay1: Rgb,
    pub overlay0: Rgb,
    pub surface1: Rgb,
    // Value colours of the grids and type badges (`var(--c-pink)`…; green / blue / yellow / red are
    // `ok_fg` / `accent` / `warn` / `danger`).
    pub pink: Rgb,
    pub mauve: Rgb,
    pub teal: Rgb,
    pub peach: Rgb,
}

impl Tokens {
    pub fn of(p: &Palette) -> Tokens {
        let h = |x: Hue| p.get(x);
        let base = h(Hue::Base);
        Tokens {
            bg: h(Hue::Mantle),
            panel: base,
            app_bg: h(Hue::Mantle),
            border: p.border,
            fg: h(Hue::Text),
            muted: h(Hue::Subtext0),
            accent: h(Hue::Blue),
            on_accent: p.on_accent,
            popover: p.popover,
            hover: h(Hue::Text).mix(0.05, base),
            selected: h(Hue::Blue).mix(0.12, base),
            row_hover: h(Hue::Text).mix(0.04, base),
            menu_hover: h(Hue::Text).mix(0.06, base),
            tab_active_border: h(Hue::Blue),
            tab_inactive_bg: h(Hue::Crust),
            th_fg: h(Hue::Subtext0),
            cell_border: p.border.mix(0.75, base),
            link: h(Hue::Blue),
            error: h(Hue::Red),
            error_bg: h(Hue::Red).mix(0.10, base),
            ok_fg: h(Hue::Green),
            ok_bg: h(Hue::Green).mix(0.14, base),
            warn_fg: h(Hue::Yellow).mix(0.65, h(Hue::Text)),
            warn_bg: h(Hue::Yellow).mix(0.12, base),
            focus_ring: h(Hue::Blue),
            placeholder: h(Hue::Overlay0),
            backdrop: p.backdrop,
            tab_active_fg: h(Hue::Text),
            row_selected: h(Hue::Blue).mix(0.12, base),
            text_selection: h(Hue::Blue).mix(f64::from(p.text_selection) / 100.0, base),
            row_divider: p.border.mix(0.75, base),
            text_strong: h(Hue::Text),
            danger: h(Hue::Red),
            warn: h(Hue::Yellow),
            run: h(Hue::Blue),
            run_hover: h(Hue::Blue).mix(0.88, h(Hue::Text)),
            subtext1: h(Hue::Subtext1),
            overlay2: h(Hue::Overlay2),
            overlay1: h(Hue::Overlay1),
            overlay0: h(Hue::Overlay0),
            surface1: h(Hue::Surface1),
            pink: h(Hue::Pink),
            mauve: h(Hue::Mauve),
            teal: h(Hue::Teal),
            peach: h(Hue::Peach),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- theme.test.ts ----

    #[test]
    fn every_concrete_bson_type_has_a_non_neutral_badge() {
        for t in ["objectId", "date", "int", "long", "double", "decimal", "binary", "string", "bool", "object", "array"] {
            assert_ne!(bson_type_badge(t).bg, ColorRef::Hue(Hue::Surface0), "{t}");
        }
    }

    #[test]
    fn unknown_bson_type_gets_the_neutral_badge() {
        assert_eq!(bson_type_badge("unknown"), Swatch { color: ColorRef::Hue(Hue::Subtext0), bg: ColorRef::Hue(Hue::Surface0) });
    }

    #[test]
    fn known_statuses_map_to_their_pill_colours() {
        assert_eq!(status_pill("paid"), Swatch { color: ColorRef::Hue(Hue::Green), bg: ColorRef::Tint(Hue::Green, 14) });
        assert_eq!(status_pill("cancelled"), Swatch { color: ColorRef::Hue(Hue::Red), bg: ColorRef::Tint(Hue::Red, 10) });
    }

    #[test]
    fn unknown_status_falls_back_to_neutral() {
        assert_eq!(status_pill("zzz"), NEUTRAL);
        assert_eq!(status_pill("refunded"), NEUTRAL);
    }

    #[test]
    fn json_value_color_per_token_kind() {
        assert_eq!(json_value_color(ValueKind::String), ColorRef::Hue(Hue::Green));
        assert_eq!(json_value_color(ValueKind::Number), ColorRef::Hue(Hue::Blue));
        assert_eq!(json_value_color(ValueKind::ObjectId), ColorRef::Hue(Hue::Mauve));
        assert_eq!(json_value_color(ValueKind::Null), ColorRef::Hue(Hue::Overlay0));
    }

    #[test]
    fn bson_value_kind_maps_scalars() {
        assert_eq!(bson_value_kind("string"), Some(ValueKind::String));
        for t in ["int", "long", "double", "decimal"] {
            assert_eq!(bson_value_kind(t), Some(ValueKind::Number), "{t}");
        }
        assert_eq!(bson_value_kind("bool"), Some(ValueKind::Bool));
        assert_eq!(bson_value_kind("objectId"), Some(ValueKind::ObjectId));
        assert_eq!(bson_value_kind("date"), Some(ValueKind::Date));
        assert_eq!(bson_value_kind("null"), Some(ValueKind::Null));
    }

    #[test]
    fn bson_value_kind_is_none_without_a_dedicated_colour() {
        for t in ["object", "array", "binary", "unknown"] {
            assert_eq!(bson_value_kind(t), None, "{t}");
        }
    }

    #[test]
    fn tint_resolves_like_css_color_mix_over_base() {
        assert_eq!(ColorRef::Tint(Hue::Green, 14).resolve(&LIGHT), LIGHT.get(Hue::Green).mix(0.14, Rgb::hex(0xffffff)));
        assert_eq!(Rgb::hex(0x000000).mix(0.5, Rgb::hex(0xffffff)), Rgb::hex(0x808080));
        assert_eq!(Rgb::hex(0x5b5fe0).to_hex(), "#5b5fe0");
    }

    #[test]
    fn hue_all_is_in_discriminant_order() {
        for (i, h) in Hue::ALL.iter().enumerate() {
            assert_eq!(*h as usize, i, "{}", h.css_name());
        }
    }

    #[test]
    fn theme_key_parses_saved_values_and_defaults_to_dark() {
        assert_eq!(ThemeKey::parse(Some("latte")), ThemeKey::Latte);
        assert_eq!(ThemeKey::parse(Some("mocha")), ThemeKey::Mocha);
        assert_eq!(ThemeKey::parse(Some("dark")), ThemeKey::Mocha);
        assert_eq!(ThemeKey::parse(None), ThemeKey::Mocha);
        assert_eq!(ThemeKey::Latte.as_str(), "latte");
        assert_eq!(ThemeKey::PREF_KEY, "theme");
        assert!(!ThemeKey::Latte.is_dark() && ThemeKey::Mocha.is_dark());
    }

    // ---- theme.contrast.test.ts: every text colour in both themes stays readable (WCAG) ----

    fn themes() -> [(&'static str, &'static Palette); 2] {
        [("light", &LIGHT), ("dark", &DARK)]
    }

    fn surfaces(p: &Palette) -> [(&'static str, Rgb); 3] {
        [("panel", p.get(Hue::Base)), ("app background", p.get(Hue::Mantle)), ("popover", p.popover)]
    }

    #[test]
    fn text_colours_are_at_least_4_5_on_every_surface() {
        for (name, p) in themes() {
            for hue in [Hue::Text, Hue::Subtext1, Hue::Subtext0, Hue::Overlay2, Hue::Overlay1, Hue::Blue] {
                for (where_, bg) in surfaces(p) {
                    let c = contrast(p.get(hue), bg);
                    assert!(c >= 4.5, "{name}: {} on {where_} = {c:.2}", hue.css_name());
                }
            }
        }
    }

    // ---- r457: WCAG AA for every text, icon, boundary and scroll bar token, both themes ----

    #[test]
    fn placeholder_grey_is_at_least_4_5() {
        for (name, p) in themes() {
            for (where_, bg) in surfaces(p) {
                let c = contrast(p.get(Hue::Overlay0), bg);
                assert!(c >= 4.5, "{name}: overlay0 on {where_} = {c:.2}");
            }
        }
    }

    fn token_surfaces(t: &Tokens) -> [(&'static str, Rgb); 3] {
        [("panel", t.panel), ("app background", t.app_bg), ("popover", t.popover)]
    }

    #[test]
    fn text_and_value_tokens_are_at_least_4_5() {
        for (name, p) in themes() {
            let t = Tokens::of(p);
            let text = [
                ("fg", t.fg), ("muted", t.muted), ("th-fg", t.th_fg), ("subtext1", t.subtext1), ("overlay2", t.overlay2),
                ("overlay1", t.overlay1), ("overlay0", t.overlay0), ("placeholder", t.placeholder), ("accent", t.accent),
                ("link", t.link), ("error", t.error), ("ok-fg", t.ok_fg), ("warn-fg", t.warn_fg), ("danger", t.danger),
                ("warn", t.warn), ("pink", t.pink), ("mauve", t.mauve), ("teal", t.teal), ("peach", t.peach),
                ("tab-active-fg", t.tab_active_fg), ("text-strong", t.text_strong),
            ];
            for (fg_name, fg) in text {
                for (where_, bg) in token_surfaces(&t) {
                    let c = contrast(fg, bg);
                    assert!(c >= 4.5, "{name}: {fg_name} on {where_} = {c:.2}");
                }
            }
            // Editor-only hues (braces, operators) on the editor background.
            for hue in [Hue::Lavender, Hue::Sapphire, Hue::Green, Hue::Red] {
                let c = contrast(p.get(hue), t.panel);
                assert!(c >= 4.5, "{name}: {} on panel = {c:.2}", hue.css_name());
            }
        }
    }

    #[test]
    fn row_text_is_readable_on_hovered_and_selected_rows() {
        for (name, p) in themes() {
            let t = Tokens::of(p);
            for (fg_name, fg) in [("fg", t.fg), ("muted", t.muted), ("subtext1", t.subtext1), ("overlay2", t.overlay2), ("overlay1", t.overlay1), ("accent", t.accent), ("ok-fg", t.ok_fg), ("danger", t.danger), ("pink", t.pink), ("teal", t.teal)] {
                for (where_, bg) in [("menu-hover", t.menu_hover), ("row-hover", t.row_hover), ("row-selected", t.row_selected)] {
                    let c = contrast(fg, bg);
                    assert!(c >= 4.5, "{name}: {fg_name} on {where_} = {c:.2}");
                }
            }
        }
    }

    #[test]
    fn component_boundaries_focus_and_scroll_thumbs_are_at_least_3() {
        for (name, p) in themes() {
            let t = Tokens::of(p);
            // surface1: control outlines, the scroll bar thumb (idle) and disabled text; overlay1: the
            // hovered / dragged thumb; accent / focus-ring: focus.
            for (fg_name, fg) in [("surface1", t.surface1), ("overlay1", t.overlay1), ("focus-ring", t.focus_ring), ("accent", t.accent)] {
                for (where_, bg) in token_surfaces(&t) {
                    let c = contrast(fg, bg);
                    assert!(c >= 3.0, "{name}: {fg_name} on {where_} = {c:.2}");
                }
            }
        }
    }

    #[test]
    fn separators_are_visible_but_lighter_than_controls() {
        for (name, p) in themes() {
            let t = Tokens::of(p);
            for (where_, bg) in token_surfaces(&t) {
                let c = contrast(t.border, bg);
                assert!(c >= 1.35, "{name}: border on {where_} = {c:.2}");
                assert!(c < contrast(t.surface1, bg), "{name}: border stays lighter than surface1 on {where_}");
            }
            assert!(contrast(t.row_divider, t.panel) >= 1.25, "{name}: row divider");
            assert_eq!(t.cell_border, t.row_divider, "{name}");
        }
    }

    #[test]
    fn status_pills_and_badges_are_readable() {
        for (name, p) in themes() {
            let t = Tokens::of(p);
            for v in ["paid", "pending", "shipped", "cancelled", "refunded"] {
                let s = status_pill(v);
                let c = contrast(s.color.resolve(p), s.bg.resolve(p));
                assert!(c >= 4.5, "{name}: {v} pill = {c:.2}");
            }
            for ty in ["objectId", "string", "int", "array", "bool", "date", "null"] {
                let s = bson_type_badge(ty);
                let c = contrast(s.color.resolve(p), s.bg.resolve(p));
                assert!(c >= 4.5, "{name}: {ty} badge = {c:.2}");
            }
            // The grid's neutral pill: muted on the border token (GridTheme `pill-bg`).
            let c = contrast(t.muted, t.border);
            assert!(c >= 4.5, "{name}: neutral grid pill = {c:.2}");
        }
    }

    #[test]
    fn status_text_is_readable_on_its_tinted_background() {
        for (name, p) in themes() {
            let base = p.get(Hue::Base);
            let (red, green, yellow) = (p.get(Hue::Red), p.get(Hue::Green), p.get(Hue::Yellow));
            assert!(contrast(red, red.mix(0.1, base)) >= 4.5, "{name}: error");
            assert!(contrast(green, green.mix(0.14, base)) >= 4.5, "{name}: ok");
            let warn_fg = yellow.mix(0.65, p.get(Hue::Text));
            assert!(contrast(warn_fg, yellow.mix(0.12, base)) >= 4.5, "{name}: warning");
            // the same pairs as resolved app tokens
            let t = Tokens::of(p);
            assert!(contrast(t.error, t.error_bg) >= 4.5 && contrast(t.ok_fg, t.ok_bg) >= 4.5 && contrast(t.warn_fg, t.warn_bg) >= 4.5);
        }
    }

    #[test]
    fn shell_tokens_follow_app_css() {
        for (name, p, sel) in [("light", &LIGHT, 0.26), ("dark", &DARK, 0.38)] {
            let (h, t) = (|x: Hue| p.get(x), Tokens::of(p));
            let base = h(Hue::Base);
            assert_eq!(t.tab_active_fg, h(Hue::Text), "{name}");
            assert_eq!(t.text_strong, h(Hue::Text), "{name}");
            assert_eq!(t.danger, h(Hue::Red), "{name}");
            assert_eq!(t.warn, h(Hue::Yellow), "{name}");
            assert_eq!(t.run, h(Hue::Blue), "{name}");
            assert_eq!(t.run_hover, h(Hue::Blue).mix(0.88, h(Hue::Text)), "{name}");
            assert_eq!(t.row_selected, h(Hue::Blue).mix(0.12, base), "{name}");
            assert_eq!(t.row_divider, p.border.mix(0.75, base), "{name}");
            assert_eq!(t.text_selection, h(Hue::Blue).mix(sel, base), "{name}");
            assert_eq!(
                [t.subtext1, t.overlay2, t.overlay1, t.overlay0, t.surface1],
                [h(Hue::Subtext1), h(Hue::Overlay2), h(Hue::Overlay1), h(Hue::Overlay0), h(Hue::Surface1)],
                "{name}"
            );
            assert_eq!([t.pink, t.mauve, t.teal, t.peach], [h(Hue::Pink), h(Hue::Mauve), h(Hue::Teal), h(Hue::Peach)], "{name}");
            assert_eq!([t.ok_fg, t.accent, t.warn, t.danger], [h(Hue::Green), h(Hue::Blue), h(Hue::Yellow), h(Hue::Red)], "{name}");
        }
    }

    #[test]
    fn muted_text_is_readable_on_hovered_and_selected_rows() {
        for (name, p) in themes() {
            let base = p.get(Hue::Base);
            assert!(contrast(p.get(Hue::Subtext0), p.get(Hue::Text).mix(0.06, base)) >= 4.5, "{name}: hover");
            assert!(contrast(p.get(Hue::Subtext0), p.get(Hue::Blue).mix(0.12, base)) >= 4.5, "{name}: selected");
        }
    }

    // ---- the port itself: palettes must equal the 0.6.0 app.css while it is still in the tree, except the
    // primitives r457 raised to WCAG AA (each keeps its 0.6.0 hue) ----

    /// (theme, primitive, 0.6.0 value).
    const AA_RAISED: [(&str, Hue, &str); 13] = [
        ("light", Hue::Pink, "#c94f9c"),
        ("light", Hue::Mauve, "#7c5ce6"),
        ("light", Hue::Peach, "#d06a1c"),
        ("light", Hue::Yellow, "#b07c00"),
        ("light", Hue::Teal, "#0f8f80"),
        ("light", Hue::Blue, "#5b5fe0"),
        ("light", Hue::Lavender, "#7b80ea"),
        ("light", Hue::Overlay1, "#6b6e75"),
        ("light", Hue::Overlay0, "#86898f"),
        ("light", Hue::Surface1, "#e0e1e5"),
        ("dark", Hue::Overlay1, "#7c818a"),
        ("dark", Hue::Overlay0, "#64686f"),
        ("dark", Hue::Surface1, "#2a2c32"),
    ];

    fn chroma(c: Rgb) -> u8 {
        c.r.max(c.g).max(c.b) - c.r.min(c.g).min(c.b)
    }

    fn hue_angle(c: Rgb) -> f64 {
        let (r, g, b) = (f64::from(c.r), f64::from(c.g), f64::from(c.b));
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        if max == min {
            return 0.0;
        }
        let h = if max == r { (g - b) / (max - min) } else if max == g { 2.0 + (b - r) / (max - min) } else { 4.0 + (r - g) / (max - min) };
        (h * 60.0).rem_euclid(360.0)
    }

    fn css_block(css: &str, selector: &str) -> std::collections::HashMap<String, String> {
        let start = css.find(&format!("{selector} {{")).expect("selector in app.css");
        let end = start + css[start..].find("\n}").expect("block end");
        css[start..end]
            .lines()
            .filter_map(|l| {
                let l = l.trim().strip_prefix("--")?;
                let (name, value) = l.split_once(':')?;
                let value = value.trim().strip_suffix(';')?.trim();
                (value.len() == 7 && value.starts_with('#')).then(|| (name.trim().to_string(), value.to_ascii_lowercase()))
            })
            .collect()
    }

    #[test]
    fn palettes_match_legacy_app_css() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../legacy/web/src/app.css");
        let Ok(css) = std::fs::read_to_string(&path) else {
            eprintln!("skipped: {} not found (legacy/web removed)", path.display());
            return;
        };
        let light = css_block(&css, ":root");
        let mut dark = light.clone();
        dark.extend(css_block(&css, ":root[data-theme=\"mocha\"]"));
        for (name, p, css) in [("light", &LIGHT, &light), ("dark", &DARK, &dark)] {
            for hue in Hue::ALL {
                let css_value = css.get(hue.css_name());
                match AA_RAISED.iter().find(|(t, h, _)| *t == name && *h == hue) {
                    Some((_, _, old)) => {
                        assert_eq!(css_value.map(String::as_str), Some(*old), "{name} {}: 0.6.0 value", hue.css_name());
                        let (was, now) = (Rgb::hex(u32::from_str_radix(&old[1..], 16).unwrap()), p.get(hue));
                        // Raised away from the background: darker in light, lighter in dark.
                        assert_eq!(now.luminance() > was.luminance(), name == "dark", "{name} {}", hue.css_name());
                        // Hue kept (greys have no stable hue: only chromatic primitives are checked).
                        if chroma(was) >= 24 {
                            assert!((hue_angle(was) - hue_angle(now)).abs() < 2.0, "{name} {}: hue kept", hue.css_name());
                        }
                    }
                    None => assert_eq!(Some(&p.get(hue).to_hex()), css_value, "{name} {}", hue.css_name()),
                }
            }
            assert_eq!(Some(&p.on_accent.to_hex()), css.get("on-accent"), "{name} on-accent");
            assert_eq!(Some(&p.popover.to_hex()), css.get("popover"), "{name} popover");
        }
    }
}
