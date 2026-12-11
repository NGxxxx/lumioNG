//! Theme + UI size: read from prefs.json (0.6.0 keys `theme` / `ui-size`), pushed into the Slint
//! `Theme` global, changed live from the View menu and saved back.

use std::sync::Arc;

use lumio_domain::theme::{Rgb, ThemeKey, Tokens};
use lumio_domain::ui_size;
use slint::{Color, ComponentHandle};

use crate::prefs::Prefs;
use crate::{AppWindow, Theme};

fn color(c: Rgb) -> Color {
    Color::from_rgb_u8(c.r, c.g, c.b)
}

fn color_alpha((c, a): (Rgb, f32)) -> Color {
    Color::from_argb_u8((a.clamp(0.0, 1.0) * 255.0).round() as u8, c.r, c.g, c.b)
}

/// Pushes the theme's tokens into the `Theme` global.
pub fn apply_theme(ui: &AppWindow, key: ThemeKey) {
    let t = Tokens::of(key.palette());
    let g = ui.global::<Theme>();
    g.set_dark(key.is_dark());
    g.set_bg(color(t.bg));
    g.set_panel(color(t.panel));
    g.set_app_bg(color(t.app_bg));
    g.set_border(color(t.border));
    g.set_fg(color(t.fg));
    g.set_muted(color(t.muted));
    g.set_accent(color(t.accent));
    g.set_on_accent(color(t.on_accent));
    g.set_popover(color(t.popover));
    g.set_hover(color(t.hover));
    g.set_selected(color(t.selected));
    g.set_row_hover(color(t.row_hover));
    g.set_menu_hover(color(t.menu_hover));
    g.set_tab_active_border(color(t.tab_active_border));
    g.set_tab_inactive_bg(color(t.tab_inactive_bg));
    g.set_th_fg(color(t.th_fg));
    g.set_cell_border(color(t.cell_border));
    g.set_link(color(t.link));
    g.set_error(color(t.error));
    g.set_error_bg(color(t.error_bg));
    g.set_ok_fg(color(t.ok_fg));
    g.set_ok_bg(color(t.ok_bg));
    g.set_warn_fg(color(t.warn_fg));
    g.set_warn_bg(color(t.warn_bg));
    g.set_focus_ring(color(t.focus_ring));
    g.set_placeholder(color(t.placeholder));
    g.set_backdrop(color_alpha(t.backdrop));
    g.set_tab_active_fg(color(t.tab_active_fg));
    g.set_row_selected(color(t.row_selected));
    g.set_text_selection(color(t.text_selection));
    g.set_row_divider(color(t.row_divider));
    g.set_text_strong(color(t.text_strong));
    g.set_danger(color(t.danger));
    g.set_warn(color(t.warn));
    g.set_run(color(t.run));
    g.set_run_hover(color(t.run_hover));
    g.set_subtext1(color(t.subtext1));
    g.set_overlay2(color(t.overlay2));
    g.set_overlay1(color(t.overlay1));
    g.set_overlay0(color(t.overlay0));
    g.set_surface1(color(t.surface1));
    g.set_pink(color(t.pink));
    g.set_mauve(color(t.mauve));
    g.set_teal(color(t.teal));
    g.set_peach(color(t.peach));
}

/// Pushes the UI-size preset (`rem` base and body text size) into the `Theme` global.
pub fn apply_ui_size(ui: &AppWindow, key: &str) {
    let rem = ui_size::ui_size_px(key) as f32;
    let g = ui.global::<Theme>();
    g.set_rem(rem);
    g.set_font_size(rem * ui_size::BODY_FONT_REM);
}

/// Applies the saved appearance and wires the View-menu callbacks.
pub fn init(ui: &AppWindow, prefs: &Arc<Prefs>) {
    let theme = ThemeKey::parse(prefs.get(ThemeKey::PREF_KEY).as_deref());
    let size = ui_size::parse(prefs.get(ui_size::PREF_KEY).as_deref());
    apply_theme(ui, theme);
    apply_ui_size(ui, size);
    ui.set_theme_key(theme.as_str().into());
    ui.set_ui_size_key(size.into());

    {
        let (prefs, weak) = (prefs.clone(), ui.as_weak());
        ui.on_set_theme(move |v| {
            let Some(ui) = weak.upgrade() else { return };
            let key = ThemeKey::parse(Some(v.as_str()));
            apply_theme(&ui, key);
            ui.set_theme_key(key.as_str().into());
            prefs.set(ThemeKey::PREF_KEY, key.as_str());
        });
    }
    {
        let (prefs, weak) = (prefs.clone(), ui.as_weak());
        ui.on_set_ui_size(move |v| {
            let Some(ui) = weak.upgrade() else { return };
            let key = ui_size::parse(Some(v.as_str()));
            apply_ui_size(&ui, key);
            super::settings::sync_row_heights(&ui);
            ui.set_ui_size_key(key.into());
            prefs.set(ui_size::PREF_KEY, key);
        });
    }
}

#[cfg(test)]
mod tests {
    use lumio_domain::theme::{Hue, Rgb, DARK, LIGHT};
    use lumio_editor::theme::EditorTheme;

    fn rgb(v: u32) -> Rgb {
        Rgb::hex(v)
    }

    /// lumio-editor keeps its own copy of the primitives (it does not depend on lumio-domain); the
    /// WCAG AA raises must reach the editors too.
    #[test]
    fn editor_palette_follows_the_app_theme() {
        for (e, p) in [(EditorTheme::light(), &LIGHT), (EditorTheme::dark(), &DARK)] {
            let name = if e.dark { "dark" } else { "light" };
            let pairs = [
                ("key", e.key, Hue::Mauve),
                ("string", e.string, Hue::Green),
                ("number", e.number, Hue::Blue),
                ("boolean", e.boolean, Hue::Pink),
                ("func", e.func, Hue::Teal),
                ("brace", e.brace, Hue::Lavender),
                ("op", e.op, Hue::Sapphire),
                ("comment", e.comment, Hue::Overlay0),
                ("gutter", e.gutter_foreground, Hue::Overlay1),
                ("field border", e.field_border, Hue::Surface1),
                ("accent", e.accent, Hue::Blue),
                ("background", e.background, Hue::Base),
            ];
            for (what, got, hue) in pairs {
                assert_eq!(rgb(got), p.get(hue), "{name} {what}");
            }
        }
    }
}
