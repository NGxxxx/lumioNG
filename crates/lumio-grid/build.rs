//! 1. Publishes the `.slint` library folder to dependents (`DEP_LUMIO_GRID_UI_DIR`).
//! 2. Compiles `demo/grid_demo.slint`, a stand-in *host* window that imports the grid exactly the
//!    way the app will (`import { DataTable } from "@lumio-grid/data_grid.slint"`, resolved through
//!    a library path). Its generated types are used only by the example and the tests
//!    (`slint::include_modules!()`); the library code never names a generated type.
use std::collections::HashMap;
use std::path::PathBuf;

fn main() {
    let ui_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR")).join("ui");
    println!("cargo::metadata=UI_DIR={}", ui_dir.display());
    // Debug info: the headless test finds the cell editor by its accessible label.
    let config = slint_build::CompilerConfiguration::new()
        .with_debug_info(true)
        .with_library_paths(HashMap::from([("lumio-grid".to_string(), ui_dir)]));
    slint_build::compile_with_config("demo/grid_demo.slint", config).expect("compile demo/grid_demo.slint");
}
