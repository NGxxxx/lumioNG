//! Headless test of the Slint widget glue with Slint's testing backend (no window is shown on
//! screen). One test function: the platform can only be initialised once per process.
//!
//! IME: composition events are injected exactly as the winit backend turns `Ime::Preedit` /
//! `Ime::Commit` into `InternalKeyEvent`s (see `i-slint-backend-winit` `winitwindowadapter.rs`).
//! This proves the Slint side of the path (TextInput overlay → preedit → commit → editor); it
//! cannot prove that ibus/fcitx deliver those events to winit on this desktop.

use i_slint_core::input::{InternalKeyEvent, KeyEvent, KeyEventType};
use lumio_editor::completion::{CompletionItem, CompletionResult};
use lumio_editor::editor::HostCommand;
use lumio_editor::theme::EditorTheme;
use lumio_editor::ui::EditorDemo;
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model};

fn press(ui: &EditorDemo, text: &str) {
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.into() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: text.into() });
}

fn ctrl(ui: &EditorDemo, c: char) {
    let ctl: slint::SharedString = Key::Control.into();
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: ctl.clone() });
    press(ui, &c.to_string());
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: ctl });
}

fn preedit(ui: &EditorDemo, text: &str) {
    let ev = InternalKeyEvent {
        event_type: KeyEventType::UpdateComposition,
        preedit_text: text.into(),
        ..Default::default()
    };
    ui.window().dispatch_event(WindowEvent::internal(ev));
}

fn commit(ui: &EditorDemo, text: &str) {
    let mut key_event = KeyEvent::default();
    key_event.text = text.into();
    let ev = InternalKeyEvent { event_type: KeyEventType::CommitComposition, key_event, ..Default::default() };
    ui.window().dispatch_event(WindowEvent::internal(ev));
}

#[test]
fn widget_end_to_end_headless() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = EditorDemo::new().expect("create window");
    ui.window().set_size(slint::LogicalSize::new(800.0, 600.0));
    ui.show().expect("show (testing backend)");
    let w = lumio_editor::attach_code_editor!(&ui, EditorDemo, "db.users.find({})", EditorTheme::dark());
    w.focus();

    // --- lazy line model -------------------------------------------------------------------
    let lines = ui.get_editor_lines();
    assert_eq!(lines.row_count(), 1);
    let row = lines.row_data(0).unwrap();
    assert_eq!(row.2, 0, "caret");
    let runs: Vec<String> = row.5.iter().map(|r| r.2.to_string()).collect();
    assert_eq!(runs.concat(), "db.users.find({})");
    assert!(ui.get_char_width() > 0.0, "char width measured from a Text element");

    // --- keys through TextInput.key-pressed → keymap → buffer -------------------------------
    press(&ui, &char::from(Key::End).to_string());
    press(&ui, ";");
    press(&ui, &char::from(Key::Return).to_string());
    for c in "x = ".chars() {
        press(&ui, &c.to_string());
    }
    assert_eq!(w.text(), "db.users.find({});\nx = ");
    assert_eq!(ui.get_editor_lines().row_count(), 2, "row_added notified");
    assert_eq!(ui.get_editor_view().1, 1);
    assert_eq!(ui.get_editor_view().0, 4);

    // --- IME (telex "a" + "a" → "â", then "ư"): preedit shown by the overlay, commit inserted --
    preedit(&ui, "a");
    assert_eq!(ui.get_preedit(), "a");
    preedit(&ui, "â");
    assert_eq!(ui.get_preedit(), "â");
    assert_eq!(w.text(), "db.users.find({});\nx = ", "preedit is not in the document");
    commit(&ui, "â");
    assert_eq!(ui.get_preedit(), "");
    assert_eq!(w.text(), "db.users.find({});\nx = â");
    preedit(&ui, "ư");
    commit(&ui, "ư");
    assert_eq!(w.text(), "db.users.find({});\nx = âư");
    assert_eq!(ui.get_editor_view().0, 6, "caret after the committed text (char columns)");

    // --- undo groups typing; IME commits are their own steps ---------------------------------
    ctrl(&ui, 'z');
    assert_eq!(w.text(), "db.users.find({});\nx = â");

    // --- clipboard through the hidden TextInput (testing backend has a clipboard) -----------
    ctrl(&ui, 'a');
    ctrl(&ui, 'c');
    press(&ui, &char::from(Key::End).to_string());
    ctrl(&ui, 'v');
    assert_eq!(w.text(), "db.users.find({});\nx = âdb.users.find({});\nx = â");

    // --- host command + pointer ----------------------------------------------------------------
    let ran = std::rc::Rc::new(std::cell::Cell::new(false));
    let r2 = ran.clone();
    w.on_host_command(move |_| r2.set(true));
    press(&ui, &char::from(Key::F9).to_string());
    assert!(ran.get());
    w.pointer(0, 3, 0, false);
    w.pointer(0, 8, 1, true);
    assert_eq!(w.core.borrow().buffer.selected_text(), "users");

    // --- completion popup: source, keyboard, mouse, window over a long list -------------------
    w.set_text("db.users");
    press(&ui, &char::from(Key::End).to_string());
    w.set_completion_source(Some(Box::new(|_text: &str, caret: usize, _explicit: bool| {
        let mut items = vec![CompletionItem::method("find", Some("cursor")), CompletionItem::method("findOne", None)];
        items.extend((0..20).map(|i| CompletionItem::plain(&format!("field{i:02}"))));
        Some(CompletionResult { from: caret, to: caret, items })
    })));
    press(&ui, ".");
    let (col, items, line, open, selected) = ui.get_editor_completion();
    assert!(open);
    assert_eq!((line, col, selected), (0, 9, 0), "anchored at the word start");
    assert_eq!(items.row_count(), lumio_editor::widget::COMPLETION_ROWS, "a window of the 22 items");
    assert_eq!(items.row_data(0).unwrap(), ("cursor".into(), "find".into()), "(detail, label)");
    press(&ui, "f");
    assert_eq!(ui.get_editor_completion().1.row_count(), 8, "`f` matches all 22: still a window of 8");
    press(&ui, "i");
    press(&ui, "n");
    assert_eq!(ui.get_editor_completion().1.row_count(), 2);
    press(&ui, &char::from(Key::DownArrow).to_string());
    assert_eq!(ui.get_editor_completion().4, 1);
    press(&ui, &char::from(Key::Return).to_string());
    assert_eq!(w.text(), "db.users.findOne()", "Enter accepts the snippet");
    assert!(!ui.get_editor_completion().3, "closed after accept");
    press(&ui, &char::from(Key::End).to_string());
    press(&ui, ".");
    for _ in 0..10 {
        press(&ui, &char::from(Key::DownArrow).to_string());
    }
    let (_, items, _, _, selected) = ui.get_editor_completion();
    assert_eq!(selected as usize, lumio_editor::widget::COMPLETION_ROWS - 1, "window follows the selection");
    assert_eq!(items.row_data(selected as usize).unwrap().1, "field08");
    w.command("completion-scroll", -3);
    assert_eq!(ui.get_editor_completion().4, lumio_editor::widget::COMPLETION_ROWS as i32 + 2, "wheel leaves the selection");
    w.command("completion-click", 2);
    assert_eq!(w.text(), "db.users.findOne().field00", "click accepts the clicked row");
    press(&ui, ".");
    press(&ui, &char::from(Key::Escape).to_string());
    assert!(!ui.get_editor_completion().3, "Escape closes");
    w.set_completion_source(None);

    // --- search / replace panel: keys go to the panel's fields while they have focus ----------
    w.set_text("let a = 1;\nlet b = a;\nlet c = 3;");
    ctrl(&ui, 'f');
    assert_eq!(ui.get_editor_search(), (0, 0, true), "open, empty query");
    for c in "let".chars() {
        press(&ui, &c.to_string());
    }
    assert_eq!(w.text(), "let a = 1;\nlet b = a;\nlet c = 3;", "typed into the find field, not the document");
    assert_eq!(ui.get_editor_search(), (3, 0, true), "3 matches, none selected");
    let marks = |row: usize| ui.get_editor_lines().row_data(row).unwrap().3.iter().collect::<Vec<_>>();
    assert_eq!(marks(1), vec![(0, false, 3)], "(col, current, len)");
    press(&ui, &char::from(Key::Return).to_string());
    assert_eq!(ui.get_editor_search().1, 1, "Enter: next match selected");
    assert_eq!(marks(0), vec![(0, true, 3)]);
    press(&ui, &char::from(Key::Return).to_string());
    assert_eq!(ui.get_editor_search().1, 2);
    // Shift+Enter: previous.
    let shift: slint::SharedString = Key::Shift.into();
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: shift.clone() });
    press(&ui, &char::from(Key::Return).to_string());
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: shift });
    assert_eq!(ui.get_editor_search().1, 1);
    // Replace through the commands the panel's buttons send (the field text is in the panel).
    w.search_changed("let", "var", false, true);
    w.command("search-replace", 0);
    assert_eq!(w.text(), "var a = 1;\nlet b = a;\nlet c = 3;", "replaced the selected match");
    w.command("search-replace-all", 0);
    assert_eq!(w.text(), "var a = 1;\nvar b = a;\nvar c = 3;");
    assert_eq!(ui.get_editor_search(), (0, 0, true));
    press(&ui, &char::from(Key::Escape).to_string());
    assert!(!ui.get_editor_search().2, "Escape in the field closes the panel");
    press(&ui, "x");
    assert!(w.text().contains('x'), "focus is back in the editor");
    // Ctrl+H with a selection prefills the query.
    w.pointer(0, 0, 2, false);
    ctrl(&ui, 'h');
    assert_eq!(ui.get_editor_search().0, 2, "query `var`, whole word kept: `varx` (x typed after the last replacement) is no match");
    w.command("search-close", 0);

    // --- long lines, context-menu commands, read-only, caret blink ----------------------------
    w.set_text("short\nshort");
    assert_eq!(ui.get_editor_view().4, 5, "max-line-len");
    press(&ui, &char::from(Key::End).to_string());
    for _ in 0..30 {
        press(&ui, "x");
    }
    assert_eq!(ui.get_editor_view().4, 35, "grows while typing (horizontal scroll extent)");
    let host_cmds = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let h2 = host_cmds.clone();
    w.on_host_command(move |c| h2.borrow_mut().push(c));
    w.command("menu-select-all", 0);
    assert!(ui.get_editor_view().2, "has-selection");
    w.command("menu-run-selection", 0);
    w.command("menu-format", 0);
    assert_eq!(*host_cmds.borrow(), vec![HostCommand::RunSelection, HostCommand::Format]);
    w.command("menu-copy", 0);
    w.command("menu-cut", 0);
    assert_eq!(w.text(), "");
    w.command("menu-paste", 0);
    assert_eq!(w.text(), "short\nshort".to_string() + &"x".repeat(30));
    w.set_read_only(true);
    assert!(ui.get_editor_view().5, "read-only pushed");
    w.command("menu-select-all", 0);
    w.command("menu-cut", 0);
    press(&ui, "y");
    assert_eq!(w.text().len(), 41, "read-only drops cut and typing");
    w.set_read_only(false);
    // Blink: steady right after a caret move, then toggles every 600 ms while focused.
    press(&ui, &char::from(Key::Home).to_string());
    assert!(ui.get_caret_on());
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(650));
    assert!(ui.get_caret_on(), "held for one tick after the move");
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(600));
    assert!(!ui.get_caret_on(), "blinked off");
    press(&ui, &char::from(Key::End).to_string());
    assert!(ui.get_caret_on(), "a caret move shows it again");

    // --- 5k-line document: keystroke latency on the UI path (reparse deferred) ----------------
    // Timings are printed (debug build, testing backend, no rendering); only content is asserted.
    let line = "db.orders.aggregate([{ $match: { status: \"A\", total: { $gt: 100 } } }]);\n";
    let t = std::time::Instant::now();
    w.set_text(&line.repeat(5000));
    w.flush_reparse();
    w.pointer(2500, 10, 0, false);
    let load = t.elapsed();
    let timed = |text: &str| {
        let t = std::time::Instant::now();
        press(&ui, text);
        t.elapsed()
    };
    let mut keys = Vec::new();
    for c in "abc".chars() {
        keys.push(timed(&c.to_string()));
    }
    let enter = timed(&char::from(Key::Return).to_string());
    let backspace = timed(&char::from(Key::Backspace).to_string());
    // Tab indents (handled, so Slint never runs focus navigation); Shift+Tab outdents.
    let tab = timed("\t");
    let backtab = timed(&char::from(Key::Backtab).to_string());
    assert!(w.text().lines().nth(2500).unwrap().starts_with("db.orders.abc aggregate"), "soft tab to col 14");
    // Escape then Tab: the key is left to Slint, which moves focus (the old cost, now opt-in).
    press(&ui, &char::from(Key::Escape).to_string());
    let esc_tab = timed("\t");
    assert!(w.text().lines().nth(2500).unwrap().starts_with("db.orders.abc aggregate"), "no indent after Escape");
    w.focus();
    // The reparse runs on the worker thread: UI-thread cost is the snapshot and the install.
    let (bg_submit, bg_worker, bg_install) = w.measure_background_reparse().expect("typing left the tree stale");
    // Timer-driven path (debounce -> worker -> poll -> install), with mocked time.
    press(&ui, "q");
    assert!(w.core.borrow().highlighter.is_stale());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while (w.core.borrow().highlighter.is_stale() || w.core.borrow().highlighter.is_reparsing())
        && std::time::Instant::now() < deadline
    {
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(25));
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(!w.core.borrow().highlighter.is_stale() && !w.core.borrow().highlighter.is_reparsing(), "installed by the poll timer");
    eprintln!(
        "5k lines: load+parse {load:?}; keys {keys:?}; enter {enter:?}; backspace {backspace:?}; \
         tab(indent) {tab:?}; shift+tab {backtab:?}; escape+tab(focus nav) {esc_tab:?}; \
         reparse on UI thread: snapshot+submit {bg_submit:?}, install {bg_install:?} (worker parse {bg_worker:?})"
    );
    assert_eq!(ui.get_editor_lines().row_count(), 5001);
}
