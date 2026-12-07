//! The editor glue drives a component generated in ANOTHER crate (this one), and the Slint side
//! reads the pushed tuples under the right field names.

use lumio_editor::theme::EditorTheme;
use lumio_editor::widget::color;
use lumio_editor_host_check::{HostThing, HostWindow};
use slint::platform::WindowEvent;
use slint::ComponentHandle;

#[test]
fn foreign_host_drives_the_editor() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = HostWindow::new().expect("create window");
    ui.set_thing(HostThing { name: "host-owned type".into() });
    ui.window().set_size(slint::LogicalSize::new(600.0, 400.0));
    ui.show().expect("show (testing backend)");
    let theme = EditorTheme::dark();
    let w = lumio_editor::attach_code_editor!(&ui, HostWindow, "let x = 1;\nf(a)", theme);
    w.focus();

    // Select from line 0 col 4 to line 1 col 2 (after "(").
    w.pointer(0, 4, 0, false);
    w.pointer(1, 2, 1, true);
    assert_eq!(ui.get_probe_number(), 2);
    assert_eq!(ui.get_probe_caret(), 2);
    assert_eq!(ui.get_probe_sel_start(), 4);
    assert_eq!(ui.get_probe_sel_end(), 11, "line break counts as one column");
    assert_eq!((ui.get_probe_bracket_a(), ui.get_probe_bracket_b()), (1, 3));
    assert_eq!(ui.get_probe_run_text(), "let");
    assert_eq!(ui.get_probe_run_col(), 3);
    assert_eq!((ui.get_probe_caret_line(), ui.get_probe_caret_col()), (1, 2));
    assert_eq!(ui.get_probe_line_count(), 2);
    assert!(ui.get_probe_has_selection());
    assert_eq!(ui.get_probe_bg(), color(theme.background));
    assert_eq!(ui.get_probe_fg(), color(theme.foreground));
    assert_eq!(ui.get_probe_selection(), color(theme.selection));
    assert_eq!(ui.get_probe_panel(), color(theme.panel));
    assert_eq!(ui.get_probe_accent(), color(theme.accent));

    // Keys reach the glue through the host's own callback.
    let end: slint::SharedString = slint::platform::Key::End.into();
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: end.clone() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: end });
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: ";".into() });
    assert_eq!(w.text(), "let x = 1;\nf(a);");
}
