//! Command log (port of `commandLog.svelte.ts` + `CommandLog.svelte` + `CommandLogView.svelte`): the
//! mongosh form of the commands the app ran, newest last, at most [`LIMIT`] entries within a memory
//! budget (older entries are cut to a preview). Docked under the main panel (`ShellUi.log-open`).
//!
//! "Save to file" (prefs key `command-log-to-file`, off by default): every command is also
//! appended in full to a daily file (`lumio_core::services::command_log`, kept 7 days / 100 MB); a
//! clipped entry then reads its full text back from that file.

use std::sync::{Arc, Mutex};

use lumio_core::services::command_log::{command_log_append, command_log_clear, command_log_dir, command_log_read, CommandLogFile};
use lumio_domain::command_log_budget::{clip_text, enforce_budget, BudgetEntry};
use slint::{ComponentHandle, ModelRc, VecModel};

use super::confirm::{Ask, Confirm};
use super::host::row;
use crate::bridge::{lock, Bridge};
use crate::controllers::now_ms;
use crate::controllers::sessions::Sessions;
use crate::controllers::toasts;
use crate::local_time::utc_offset_minutes;
use crate::msg::{error_msg, msg, text_now};
use crate::prefs::Prefs;
use crate::{AppWindow, CmdLogUi, Msg, TableRow, ToastLevel};

pub const LIMIT: usize = 500;
/// Legacy `LOG_CHAR_BUDGET` / `LOG_ENTRY_MAX` / `LOG_PREVIEW`.
pub const CHAR_BUDGET: usize = 8_000_000;
pub const ENTRY_MAX: usize = 2_000_000;
pub const PREVIEW: usize = 4000;
/// Prefs key (`"true"` / `"false"`).
pub const TO_FILE_KEY: &str = "command-log-to-file";

/// Where an entry's full text was written: `(path, offset, length)` (core `LogFileRef`).
pub type FileRef = (String, u64, u64);

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub n: u64,
    pub text: String,
    /// Length of the full command (chars).
    pub length: usize,
    pub clipped: bool,
    pub session: String,
    pub at_ms: i64,
    pub took_ms: u64,
    /// Set once the full text is in the log file ("Save to file" on).
    pub file: Option<FileRef>,
}

impl BudgetEntry for Entry {
    fn text(&self) -> &str {
        &self.text
    }
    fn clip_to(&mut self, text: String) {
        self.text = text;
        self.clipped = true;
    }
}

/// Appends an entry to `list` keeping [`LIMIT`] and the memory budget.
pub fn append(list: &mut Vec<Entry>, mut e: Entry) {
    if e.text.chars().count() > ENTRY_MAX {
        e.text = clip_text(&e.text, PREVIEW).to_string();
        e.clipped = true;
    }
    list.push(e);
    if list.len() > LIMIT {
        let extra = list.len() - LIMIT;
        list.drain(..extra);
    }
    if let Some(next) = enforce_budget(list, CHAR_BUDGET, PREVIEW) {
        *list = next;
    }
}

/// The file header line of one command: `"<local stamp>  <connection>  <ms> ms"`.
pub fn file_header(at_ms: i64, label: &str, took_ms: u64, off: &dyn Fn(i64) -> i32) -> String {
    format!("{}  {label}  {took_ms} ms", lumio_domain::local_time::format_local_stamp(at_ms, off))
}

/// Only the text `"true"` is on.
pub fn to_file_enabled(v: Option<&str>) -> bool {
    v == Some("true")
}

/// Local "HH:MM:SS".
fn clock(ms: i64) -> String {
    lumio_domain::change_events::format_clock(ms, &utc_offset_minutes).chars().take(8).collect()
}

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    n: u64,
    selected: Option<u64>,
    /// Full text of the selected clipped entry, read back from the log file.
    full: Option<(u64, String)>,
    to_file: bool,
    /// The last write to the log file failed (cleared by the next success).
    file_error: bool,
}

pub struct CommandLog {
    b: Bridge,
    sessions: Arc<Sessions>,
    prefs: Arc<Prefs>,
    confirm: Arc<Confirm>,
    st: Mutex<State>,
}

impl CommandLog {
    pub fn new(b: Bridge, sessions: Arc<Sessions>, prefs: Arc<Prefs>, confirm: Arc<Confirm>) -> Arc<CommandLog> {
        let to_file = to_file_enabled(prefs.get(TO_FILE_KEY).as_deref());
        Arc::new(CommandLog { b, sessions, prefs, confirm, st: Mutex::new(State { to_file, ..State::default() }) })
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<CmdLogUi>();
        g.set_to_file(lock(&self.st).to_file);
        let me = self.clone();
        g.on_opened(move || me.b.with_ui(|ui| me.push(ui)));
        let me = self.clone();
        g.on_select(move |i| me.select(i));
        let me = self.clone();
        g.on_copy_selected(move || me.copy_selected());
        let me = self.clone();
        g.on_copy_row(move |i| me.copy_row(i));
        let me = self.clone();
        g.on_clear(move || {
            {
                let mut st = lock(&me.st);
                st.entries.clear();
                st.selected = None;
                st.full = None;
            }
            me.b.with_ui(|ui| me.push(ui));
        });
        let me = self.clone();
        g.on_set_to_file(move |on| me.set_to_file(on));
        let me = self.clone();
        g.on_copy_folder(move || me.copy_folder());
        let me = self.clone();
        g.on_delete_files(move || me.ask_delete_files());
    }

    fn set_to_file(&self, on: bool) {
        {
            let mut st = lock(&self.st);
            st.to_file = on;
            if !on {
                st.file_error = false;
            }
        }
        self.prefs.set(TO_FILE_KEY, if on { "true" } else { "false" });
        self.b.with_ui(|ui| self.push(ui));
    }

    fn select(self: &Arc<Self>, i: i32) {
        let read = {
            let mut st = lock(&self.st);
            let e = usize::try_from(i).ok().and_then(|i| st.entries.get(i)).cloned();
            st.selected = e.as_ref().map(|e| e.n);
            st.full = None;
            e.filter(|e| e.clipped).and_then(|e| e.file.map(|f| (e.n, f)))
        };
        self.b.with_ui(|ui| self.push(ui));
        // A clipped entry's full text comes back from the log file; on failure
        // (file cleared or rotated) the preview stays with its note.
        if let Some((n, (path, offset, length))) = read {
            let (core, me) = (self.b.core.clone(), self.clone());
            self.b.run(async move { command_log_read(core, path, offset, length) }, move |ui, res| {
                if let Ok(text) = res {
                    let mut st = lock(&me.st);
                    if st.selected == Some(n) {
                        st.full = Some((n, text));
                    }
                }
                me.push(ui);
            });
        }
    }

    fn copy_folder(&self) {
        match command_log_dir(self.b.core.clone()) {
            Ok(dir) => self.b.with_ui(|ui| {
                ui.invoke_copy_text(dir.into());
                toasts::push(ui, ToastLevel::Info, msg("command_log_path_copied", &[]));
            }),
            Err(e) => self.b.with_ui(|ui| toasts::push(ui, ToastLevel::Error, error_msg(&e))),
        }
    }

    fn ask_delete_files(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let ask = Ask {
            title: msg("command_log_clear_files_title", &[]),
            message: msg("command_log_clear_files_message", &[]),
            detail: String::new(),
            action: msg("command_log_clear_files", &[]),
            expect: String::new(),
            prod: false,
        };
        let me = self.clone();
        self.confirm.ask(&ui, ask, move |_| me.delete_files());
    }

    fn delete_files(&self) {
        let core = self.b.core.clone();
        self.b.run(async move { command_log_clear(core.clone(), core.state::<CommandLogFile>()) }, |ui, res| match res {
            Ok(n) => toasts::push(ui, ToastLevel::Info, crate::msg::msg_count("command_log_files_deleted", n as usize)),
            Err(e) => toasts::push(ui, ToastLevel::Error, error_msg(&e)),
        });
    }

    /// Records a command run on `session` that took `took_ms`. Any thread.
    pub fn record(self: &Arc<Self>, session: &str, text: String, took_ms: u64) {
        let at_ms = now_ms();
        let (file_text, n) = {
            let mut st = lock(&self.st);
            st.n += 1;
            let length = text.chars().count();
            let file_text = st.to_file.then(|| text.clone());
            let n = st.n;
            append(&mut st.entries, Entry { n, text, length, clipped: false, session: session.to_string(), at_ms, took_ms, file: None });
            (file_text, st.n)
        };
        if let Some(text) = file_text {
            let label = self.label(session);
            let header = file_header(at_ms, &label, took_ms, &utc_offset_minutes);
            let (core, me) = (self.b.core.clone(), self.clone());
            self.b.run(async move { command_log_append(core.clone(), header, text, core.state::<CommandLogFile>()).await }, move |ui, res| {
                {
                    let mut st = lock(&me.st);
                    match res {
                        Ok(f) => {
                            st.file_error = false;
                            if let Some(e) = st.entries.iter_mut().find(|e| e.n == n) {
                                e.file = Some((f.path, f.offset, f.length));
                            }
                        }
                        Err(_) => st.file_error = true,
                    }
                }
                me.push(ui);
            });
        }
        // On the UI thread (records may come from the runtime).
        let me = self.clone();
        let _ = self.b.ui.upgrade_in_event_loop(move |ui| me.after_record(&ui));
    }

    /// A new entry: redraws while the log is on screen, else the status-bar "Log" button counts it as
    /// unseen. UI thread.
    pub fn after_record(&self, ui: &AppWindow) {
        if ui.get_log_visible() {
            self.push(ui);
        } else {
            let g = ui.global::<CmdLogUi>();
            g.set_unseen(g.get_unseen() + 1);
        }
    }

    /// "Copy command": the full text when known, else the kept start of a clipped entry (with the
    /// "only the start" status).
    fn copy_selected(&self) {
        let (text, partial) = {
            let st = lock(&self.st);
            let Some(e) = st.selected.and_then(|n| st.entries.iter().find(|e| e.n == n)) else { return };
            match st.full.as_ref().filter(|(n, _)| *n == e.n) {
                Some((_, full)) => (full.clone(), false),
                None => (e.text.clone(), e.clipped),
            }
        };
        self.b.with_ui(|ui| {
            ui.invoke_copy_text(text.into());
            ui.set_status(msg(if partial { "command_log_copied_partial" } else { "command_log_copied" }, &[]));
        });
    }

    /// Per-line Copy: the selected entry as "Copy command", any other row its kept text (the start
    /// only for a clipped entry, with the partial status).
    fn copy_row(&self, i: i32) {
        let pick = {
            let st = lock(&self.st);
            let Some(e) = usize::try_from(i).ok().and_then(|i| st.entries.get(i)) else { return };
            (st.selected != Some(e.n)).then(|| (e.text.clone(), e.clipped))
        };
        let Some((text, partial)) = pick else { return self.copy_selected() };
        self.b.with_ui(|ui| {
            ui.invoke_copy_text(text.into());
            ui.set_status(msg(if partial { "command_log_copied_partial" } else { "command_log_copied" }, &[]));
        });
    }

    fn label(&self, session: &str) -> String {
        self.sessions.session_info(session).map(|i| i.label).unwrap_or_else(|| session.to_string())
    }

    pub fn push(&self, ui: &AppWindow) {
        let st = lock(&self.st);
        let entries: Vec<(Entry, String)> = st.entries.iter().map(|e| (e.clone(), self.label(&e.session))).collect();
        let (selected, full, to_file, file_error) = (st.selected, st.full.clone(), st.to_file, st.file_error);
        drop(st);
        let g = ui.global::<CmdLogUi>();
        // On screen: everything logged so far has been seen.
        if ui.get_log_visible() {
            g.set_unseen(0);
        }
        g.set_to_file(to_file);
        g.set_file_error(file_error);
        push_rows(ui, &entries, selected, full);
    }
}

fn push_rows(ui: &AppWindow, entries: &[(Entry, String)], selected: Option<u64>, full: Option<(u64, String)>) {
    let g = ui.global::<CmdLogUi>();
    let lang = ui.get_language_key();
    let rows: Vec<TableRow> = entries
        .iter()
        .map(|(e, label)| {
            let mut first = e.text.lines().next().unwrap_or_default().to_string();
            // "+N chars" (selecting the row shows the whole command).
            let more = more_chars(e.length, &e.text);
            if more > 0 {
                first = format!("{first}  {}", text_now(&lang, "command_log_more", &[&more.to_string()]));
            }
            row(vec![e.n.to_string(), clock(e.at_ms), label.clone(), e.took_ms.to_string(), first], false, false, true)
        })
        .collect();
    g.set_rows(ModelRc::new(VecModel::from(rows)));
    let sel = selected.and_then(|n| entries.iter().position(|(e, _)| e.n == n));
    g.set_selected(sel.map_or(-1, |i| i as i32));
    match sel.map(|i| &entries[i].0) {
        Some(e) => {
            g.set_full_title(format!("#{}", e.n).into());
            let more = more_chars(e.length, &e.text);
            g.set_more(if more > 0 { msg("command_log_more", &[&more.to_string()]) } else { Msg::default() });
            match full.filter(|(n, _)| *n == e.n) {
                Some((_, text)) => {
                    g.set_full_text(text.into());
                    g.set_note(Msg::default());
                }
                None => {
                    g.set_full_text(e.text.as_str().into());
                    let note: Msg = if e.clipped { msg("command_log_incomplete", &[&e.text.chars().count().to_string(), &e.length.to_string()]) } else { Msg::default() };
                    g.set_note(note);
                }
            }
        }
        None => {
            g.set_more(Msg::default());
            g.set_full_title("".into());
            g.set_full_text("".into());
            g.set_note(Msg::default());
        }
    }
}

/// Characters of a command beyond the first line the list shows ("+N chars").
pub fn more_chars(length: usize, text: &str) -> usize {
    length.saturating_sub(text.lines().next().unwrap_or_default().chars().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn more_chars_counts_past_the_first_line() {
        assert_eq!(more_chars(5, "db.x"), 1);
        assert_eq!(more_chars(13, "db.x\n.find()"), 9);
        assert_eq!(more_chars(4, "db.x"), 0);
        assert_eq!(more_chars(100, "abc"), 97, "a clipped entry counts its full length");
    }

    fn e(n: u64, text: &str) -> Entry {
        Entry { n, text: text.into(), length: text.len(), clipped: false, session: "s".into(), at_ms: 0, took_ms: 1, file: None }
    }

    #[test]
    fn keeps_the_newest_entries_within_the_limit() {
        let mut list = Vec::new();
        for n in 0..(LIMIT as u64 + 3) {
            append(&mut list, e(n, "db.x.find()"));
        }
        assert_eq!(list.len(), LIMIT);
        assert_eq!(list[0].n, 3);
    }

    #[test]
    fn huge_commands_are_kept_as_a_preview() {
        let mut list = Vec::new();
        append(&mut list, e(1, &"x".repeat(ENTRY_MAX + 1)));
        assert!(list[0].clipped);
        assert_eq!(list[0].text.len(), PREVIEW);
        assert_eq!(list[0].length, ENTRY_MAX + 1);
    }

    #[test]
    fn save_to_file_is_off_unless_the_pref_says_true() {
        assert!(!to_file_enabled(None));
        assert!(!to_file_enabled(Some("false")));
        assert!(!to_file_enabled(Some("1")));
        assert!(to_file_enabled(Some("true")));
    }

    #[test]
    fn file_header_has_the_local_stamp_connection_and_duration() {
        // 2026-10-16T12:03:07.120Z at UTC+2 (0.6.0 `${stamp(at)}  ${label}  ${tookMs} ms`).
        assert_eq!(file_header(1_792_152_187_120, "Prod", 12, &|_| 120), "2026-10-16 14:03:07.120  Prod  12 ms");
    }
}
