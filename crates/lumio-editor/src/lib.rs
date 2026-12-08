//! LumioNG code editor: a pure, window-free core (`buffer`, `highlight`, `keymap`,
//! `completion`, `search`, `editor`, `theme`) plus a Slint widget (`ui/code_editor.slint`) and
//! its host-independent glue (`widget`).
//!
//! # Host recipe
//!
//! Slint generates distinct Rust types per crate, so the widget's public `.slint` interface uses
//! only builtin and anonymous struct types (Rust tuples, see the `widget::*Row` aliases) and the
//! glue reaches the host's generated component only through [`widget::EditorView`].
//!
//! 1. Depend on `lumio-editor`; its `links = "lumio_editor"` hands the host's build script
//!    `DEP_LUMIO_EDITOR_UI_DIR`, to be registered as the `lumio-editor` Slint library path.
//! 2. In the host's `.slint`: `import { CodeEditor } from "@lumio-editor/code_editor.slint";`,
//!    place `editor := CodeEditor { }` and forward its interface on the component Rust sees,
//!    with the `editor-` prefix (copy the marked block of `demo/editor_demo.slint`; typeless
//!    `property x <=> editor.y;` declarations keep the anonymous types in one place).
//! 3. In Rust: `let editor = lumio_editor::attach_code_editor!(&ui, AppWindow, text, theme);`
//!    then `editor.on_host_command(..)`, `editor.on_change(..)`, `editor.set_text(..)`.
//!
//! A component with several editors (or another naming) implements [`widget::EditorView`] for a
//! newtype around its `slint::Weak` by hand and forwards its callbacks to the `EditorWidget`
//! input methods (`key_event`, `text_committed`, `pointer`); the macro body is the template.
//! `host-check/` is a separate crate that builds this recipe end to end.

pub mod buffer;
pub mod completion;
pub mod editor;
pub mod highlight;
pub mod keymap;
pub mod search;
pub mod theme;
pub mod widget;

/// Types generated from `demo/editor_demo.slint` (`EditorDemo`): the demo window, also used by the
/// headless tests. The app does not use it.
pub mod ui {
    slint::include_modules!();
}

#[doc(hidden)]
pub mod __private {
    pub use slint;
}
