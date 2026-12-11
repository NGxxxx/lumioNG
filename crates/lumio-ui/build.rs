use std::collections::HashMap;

fn main() {
    // Bundled translations: po/<lang>/LC_MESSAGES/lumio-ui.po is compiled in (no msgfmt, no files to
    // install). The gettext domain is the crate name (slint-build uses CARGO_PKG_NAME), hence the file
    // name. The language is picked at runtime with slint::select_bundled_translation (lumio-app i18n).
    // Debug builds keep element ids / accessibility info for the headless UI tests (lumio-app
    // src/ui_tests.rs, ElementHandle search); release builds stay lean.
    // The data grid's `.slint` library comes from lumio-grid (`links`): `@lumio-grid/…`.
    let debug = std::env::var("PROFILE").as_deref() == Ok("debug");
    // Prefer the sibling crates of this checkout: with a target dir shared by several worktrees the
    // DEP_ values can point into another worktree (its build script output is reused).
    let manifest = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    let lib = |crate_dir: &str, probe: &str, dep: &str| -> std::path::PathBuf {
        let sibling = manifest.join("..").join(crate_dir).join("ui");
        if sibling.join(probe).exists() {
            sibling
        } else {
            std::env::var(dep).unwrap_or_else(|_| panic!("{crate_dir} publishes its ui dir")).into()
        }
    };
    let config = slint_build::CompilerConfiguration::new()
        .with_bundled_translations("po")
        .with_debug_info(debug)
        .with_library_paths(HashMap::from([
            ("lumio-grid".to_string(), lib("lumio-grid", "data_grid.slint", "DEP_LUMIO_GRID_UI_DIR")),
            ("lumio-editor".to_string(), lib("lumio-editor", "code_editor.slint", "DEP_LUMIO_EDITOR_UI_DIR")),
        ]));
    // The Slint compiler recurses deeply on this UI: Windows' 1 MiB main-thread stack overflows, so compile on a big one.
    std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(move || slint_build::compile_with_config("ui/app.slint", config).expect("compile ui/app.slint"))
        .expect("spawn slint compile thread")
        .join()
        .expect("slint compile thread panicked");
}
