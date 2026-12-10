//! Editor colours ported from `legacy/web/src/lib/domain/cmTheme.ts` + the palette primitives in
//! `legacy/web/src/app.css` (light `:root` and dark `:root[data-theme="mocha"]`).
//!
//! Colours are `0xRRGGBB`. CSS `color-mix(in srgb, A p%, B)` is reproduced by [`mix`].
//!
//! The primitives follow `lumio_domain::theme` (with its WCAG AA raises, ruling 457); lumio-app's
//! `editor_palette_follows_the_app_theme` test keeps them equal.

use crate::highlight::TokenKind;

/// Palette primitives used by the editor (`--c-*` in app.css).
#[derive(Clone, Copy, Debug)]
struct Palette {
    pink: u32,
    mauve: u32,
    green: u32,
    teal: u32,
    sapphire: u32,
    blue: u32,
    lavender: u32,
    text: u32,
    overlay1: u32,
    overlay0: u32,
    surface1: u32,
    surface0: u32,
    base: u32,
    mantle: u32,
}

const LIGHT: Palette = Palette {
    pink: 0xa94384,
    mauve: 0x7053d1,
    green: 0x186f4b,
    teal: 0x0c766a,
    sapphire: 0x0a76a0,
    blue: 0x575ad5,
    lavender: 0x6469bf,
    text: 0x1a1b1e,
    overlay1: 0x696b72,
    overlay0: 0x6f7176,
    surface1: 0x8e8e91,
    surface0: 0xebebee,
    base: 0xffffff,
    mantle: 0xf6f6f7,
};

const DARK: Palette = Palette {
    pink: 0xf09ac8,
    mauve: 0xc3b5ff,
    green: 0x4fc28f,
    teal: 0x6fd3e0,
    sapphire: 0x5aa9e6,
    blue: 0x8b8ff8,
    lavender: 0xb4b8ff,
    text: 0xedeef0,
    overlay1: 0x848991,
    overlay0: 0x7c8085,
    surface1: 0x626468,
    surface0: 0x1f2125,
    base: 0x111214,
    mantle: 0x0b0c0e,
};

/// CSS `color-mix(in srgb, a pct%, b)`: per channel `a*pct + b*(1-pct)`, rounded.
pub fn mix(a: u32, pct: f32, b: u32) -> u32 {
    let ch = |c: u32, s: u32| (c >> s) & 0xff;
    let m = |s: u32| ((ch(a, s) as f32 * pct + ch(b, s) as f32 * (1.0 - pct)).round() as u32) & 0xff;
    (m(16) << 16) | (m(8) << 8) | m(0)
}

/// Every colour the editor widget needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditorTheme {
    pub dark: bool,
    /// `--cream` (editor + gutter background).
    pub background: u32,
    /// `--fg` (default text, caret).
    pub foreground: u32,
    pub caret: u32,
    /// `--gray-99` (line numbers).
    pub gutter_foreground: u32,
    /// `--gray-cf` (gutter right border).
    pub gutter_border: u32,
    /// `--text-selection`.
    pub selection: u32,
    /// `--panel` (completion popup, search panel).
    pub panel: u32,
    /// `--border`.
    pub border: u32,
    /// `--menu-hover` (selected completion item).
    pub menu_hover: u32,
    /// `--bg` (search text field background).
    pub field_background: u32,
    /// `--gray-b8` (search field / button border).
    pub field_border: u32,
    /// `--accent`.
    pub accent: u32,
    // Syntax (`--j-*`).
    pub key: u32,
    pub string: u32,
    pub number: u32,
    pub boolean: u32,
    pub func: u32,
    pub brace: u32,
    pub op: u32,
    pub comment: u32,
    // Translucent overlays, 0xRRGGBBAA. ASSUMPTION: CodeMirror baseTheme defaults (cmTheme.ts does
    // not override them): `.cm-matchingBracket`, `.cm-searchMatch`, `.cm-searchMatch-selected`.
    pub bracket_match: u32,
    pub search_match: u32,
    pub search_match_current: u32,
}

impl EditorTheme {
    fn from_palette(p: Palette, dark: bool) -> Self {
        Self {
            dark,
            background: p.base,
            foreground: p.text,
            caret: p.text,
            gutter_foreground: p.overlay1,
            gutter_border: p.surface0,
            // light: blue 26% over base; dark: 38%.
            selection: mix(p.blue, if dark { 0.38 } else { 0.26 }, p.base),
            panel: p.base,
            border: p.surface0,
            menu_hover: mix(p.text, 0.06, p.base),
            field_background: p.mantle,
            field_border: p.surface1,
            accent: p.blue,
            key: p.mauve,
            string: p.green,
            number: p.blue,
            boolean: p.pink,
            func: p.teal,
            brace: p.lavender,
            op: p.sapphire,
            comment: p.overlay0,
            bracket_match: if dark { 0xbad0f847 } else { 0x328c8252 },
            search_match: if dark { 0x72a1ff59 } else { 0xffff0054 },
            search_match_current: if dark { 0x6199ff8f } else { 0xff6a0054 },
        }
    }
    pub fn light() -> Self {
        Self::from_palette(LIGHT, false)
    }
    pub fn dark() -> Self {
        Self::from_palette(DARK, true)
    }

    /// Colour of a token (the `HighlightStyle` table of cmTheme.ts).
    pub fn token_color(&self, kind: TokenKind) -> u32 {
        match kind {
            TokenKind::Property => self.key,
            TokenKind::String => self.string,
            TokenKind::Number => self.number,
            TokenKind::Bool => self.boolean,
            TokenKind::Null => self.number,
            TokenKind::Keyword => self.op,
            TokenKind::Bracket => self.brace,
            TokenKind::Function => self.func,
            TokenKind::LineComment => self.comment,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_mix_matches_css() {
        assert_eq!(mix(0x000000, 0.5, 0xffffff), 0x808080);
        assert_eq!(mix(0x5b5fe0, 0.26, 0xffffff), 0xd4d5f7);
        assert_eq!(mix(0x123456, 1.0, 0xabcdef), 0x123456);
    }

    #[test]
    fn token_colors_follow_cm_theme() {
        let l = EditorTheme::light();
        assert_eq!(l.token_color(TokenKind::Property), 0x7053d1);
        assert_eq!(l.token_color(TokenKind::String), 0x186f4b);
        assert_eq!(l.token_color(TokenKind::Null), l.token_color(TokenKind::Number));
        let d = EditorTheme::dark();
        assert_eq!(d.background, 0x111214);
        assert_eq!(d.token_color(TokenKind::Keyword), 0x5aa9e6);
        assert_eq!(d.selection, mix(0x8b8ff8, 0.38, 0x111214));
    }
}
