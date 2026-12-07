//! Compiles the demo window (a reference host) and publishes the widget's `.slint` directory to
//! dependent crates' build scripts as `DEP_LUMIO_EDITOR_UI_DIR` (via `links = "lumio_editor"`).

use std::collections::HashMap;
use std::path::PathBuf;

fn main() {
    let ui_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it")).join("ui");
    // Read by hosts as `DEP_LUMIO_EDITOR_UI_DIR`.
    println!("cargo:ui_dir={}", ui_dir.display());
    let config = slint_build::CompilerConfiguration::new()
        .with_library_paths(HashMap::from([("lumio-editor".to_string(), ui_dir.clone())]));
    slint_build::compile_with_config("demo/editor_demo.slint", config).expect("compile demo/editor_demo.slint");
}
