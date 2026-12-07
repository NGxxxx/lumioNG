use std::collections::HashMap;

fn main() {
    // Published by lumio-editor's build script (`links = "lumio_editor"`, `cargo:ui_dir=...`).
    let ui_dir = std::env::var_os("DEP_LUMIO_EDITOR_UI_DIR").expect("lumio-editor is a direct dependency");
    let config = slint_build::CompilerConfiguration::new()
        .with_library_paths(HashMap::from([("lumio-editor".to_string(), ui_dir.into())]));
    slint_build::compile_with_config("ui/host.slint", config).expect("compile ui/host.slint");
}
