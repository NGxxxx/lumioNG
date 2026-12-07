//! Command palette (Ctrl/⌘+K; port of the palette part of `appContext.svelte.ts` +
//! `CommandPalette.svelte`): the commands the native app has so far plus every collection of every
//! open session; ranking by `crate::palette`.

use std::sync::{Arc, Mutex};

use slint::{ComponentHandle, ModelRc, VecModel};

use super::sessions::Sessions;
use crate::bridge::{lock, Bridge};
use crate::i18n::catalog;
use crate::msg::msg;
use crate::palette::{filter_palette, group_matches, split_by_ranges, PaletteItem};
use crate::shortcuts::{format_combo, shortcut, Platform};
use crate::{AppWindow, ConnUi, LabelPart, PaletteRow, ShellUi};

const LIMIT: usize = 60;

/// `(id, label key, extra keywords)` of the commands offered.
const COMMANDS: &[(&str, &str, &str)] = &[
    ("file.sessionManager", "menu_session_manager", "connect connection open new"),
    ("view.toggleTheme", "palette_toggle_theme", "dark light theme"),
    ("view.nativeFrame", "menu_native_frame", "window frame title bar"),
    ("help.shortcuts", "shortcuts_title", "keys keyboard"),
    ("help.about", "menu_about", "version license"),
    ("file.quit", "menu_quit", "exit close"),
];

/// Group ids are message keys (translated in Slint).
const GROUP_ACTIONS: &str = "palette_group_actions";
const GROUP_COLLECTIONS: &str = "palette_group_collections";

#[derive(Default)]
struct State {
    items: Vec<PaletteItem>,
    /// Ids of the runnable rows on screen, in order.
    flat: Vec<String>,
}

pub struct Palette {
    b: Bridge,
    sessions: Arc<Sessions>,
    st: Mutex<State>,
}

/// Items for the commands (labels in `lang`, English as keywords so either language finds them).
pub fn command_items(lang: &str, platform: Platform) -> Vec<PaletteItem> {
    COMMANDS
        .iter()
        .map(|(id, key, kw)| {
            let label = catalog::text(key, lang).unwrap_or_else(|| key.to_string());
            let en = catalog::text(key, "en").unwrap_or_default();
            let sc = shortcut(id);
            PaletteItem {
                id: format!("cmd:{id}"),
                group: GROUP_ACTIONS.into(),
                label,
                keywords: format!("{en} {kw}"),
                shortcut: sc.map(|c| format_combo(c, platform)).unwrap_or_default(),
                ..Default::default()
            }
        })
        .collect()
}

/// Encodes a collection target as an item id (unit separators never occur in names from the server
/// in practice; ids are only decoded by [`parse_collection_id`]).
pub fn collection_id(session: &str, db: &str, coll: &str) -> String {
    format!("ns:{session}\u{1f}{db}\u{1f}{coll}")
}

pub fn parse_collection_id(id: &str) -> Option<(String, String, String)> {
    let rest = id.strip_prefix("ns:")?;
    let mut it = rest.splitn(3, '\u{1f}');
    Some((it.next()?.to_string(), it.next()?.to_string(), it.next()?.to_string()))
}

impl Palette {
    pub fn new(b: Bridge, sessions: Arc<Sessions>) -> Arc<Palette> {
        Arc::new(Palette { b, sessions, st: Mutex::new(State::default()) })
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<ShellUi>();
        let me = self.clone();
        g.on_palette_query(move |q| me.query(&q));
        let me = self.clone();
        g.on_palette_run(move |i| me.run(i));
        let me = self.clone();
        ui.on_open_palette(move || me.open());
    }

    pub fn open(&self) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let lang = ui.get_language_key().to_string();
        let mut items = command_items(&lang, Platform::current());
        for (sid, label, db, coll) in self.sessions.palette_namespaces() {
            items.push(PaletteItem {
                id: collection_id(&sid, &db, &coll),
                group: GROUP_COLLECTIONS.into(),
                keywords: format!("{db}.{coll}"),
                detail: format!("{db} · {label}"),
                label: coll,
                ..Default::default()
            });
        }
        lock(&self.st).items = items;
        let g = ui.global::<ShellUi>();
        g.set_palette_active(0);
        g.set_modal("palette".into());
        self.query("");
    }

    fn query(&self, q: &str) {
        let (rows, flat) = {
            let st = lock(&self.st);
            let groups = group_matches(filter_palette(&st.items, q, LIMIT));
            let mut rows = Vec::new();
            let mut flat = Vec::new();
            for g in groups {
                rows.push(PaletteRow { header: true, group: msg(&g.group, &[]), index: -1, ..Default::default() });
                for m in g.matches {
                    let parts: Vec<LabelPart> = split_by_ranges(&m.item.label, &m.ranges).into_iter().map(|(text, hit)| LabelPart { text: text.into(), hit }).collect();
                    rows.push(PaletteRow {
                        header: false,
                        group: Default::default(),
                        parts: ModelRc::new(VecModel::from(parts)),
                        detail: m.item.detail.as_str().into(),
                        shortcut: m.item.shortcut.as_str().into(),
                        index: flat.len() as i32,
                    });
                    flat.push(m.item.id.clone());
                }
            }
            (rows, flat)
        };
        let count = flat.len() as i32;
        lock(&self.st).flat = flat;
        self.b.with_ui(|ui| {
            let g = ui.global::<ShellUi>();
            g.set_palette_rows(ModelRc::new(VecModel::from(rows)));
            g.set_palette_count(count);
        });
    }

    fn run(&self, index: i32) {
        let id = usize::try_from(index).ok().and_then(|i| lock(&self.st).flat.get(i).cloned());
        let Some(id) = id else { return };
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<ShellUi>();
        g.set_modal("".into());
        if let Some((sid, db, coll)) = parse_collection_id(&id) {
            self.sessions.open_collection(&sid, db, coll);
            return;
        }
        match id.strip_prefix("cmd:").unwrap_or_default() {
            "file.sessionManager" => ui.global::<ConnUi>().set_manager_open(true),
            "view.toggleTheme" => ui.invoke_set_theme(if ui.get_theme_key() == "latte" { "mocha".into() } else { "latte".into() }),
            "view.nativeFrame" => g.invoke_set_native_frame(!g.get_native_frame()),
            "help.shortcuts" => ui.invoke_open_shortcuts(),
            "help.about" => g.set_modal("about".into()),
            "file.quit" => ui.invoke_quit(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_ids_round_trip_with_dots_and_slashes() {
        let id = collection_id("conn:3", "app", "a/b.c:d");
        assert_eq!(parse_collection_id(&id), Some(("conn:3".into(), "app".into(), "a/b.c:d".into())));
        assert_eq!(parse_collection_id("cmd:help.about"), None);
    }

    #[test]
    fn commands_are_found_in_either_language() {
        let vi = command_items("vi", Platform::Other);
        let r = filter_palette(&vi, "about", 10);
        assert_eq!(r.first().map(|m| m.item.id.as_str()), Some("cmd:help.about"), "English keyword matches a Vietnamese label");
        let about = vi.iter().find(|i| i.id == "cmd:help.about").unwrap();
        assert_eq!(about.shortcut, "F1");
        let en = command_items("en", Platform::Other);
        assert_eq!(filter_palette(&en, "session", 10)[0].item.id, "cmd:file.sessionManager");
    }
}
