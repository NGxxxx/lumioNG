fn main() {
    // Bundled translations: po/<lang>/LC_MESSAGES/lumio-app.po is compiled into the binary (no msgfmt,
    // no files to install). The language is picked at runtime with slint::select_bundled_translation.
    // Debug builds keep element ids / accessibility info for the headless UI tests (src/ui_tests.rs,
    // ElementHandle search); release builds stay lean.
    let debug = std::env::var("PROFILE").as_deref() == Ok("debug");
    let config = slint_build::CompilerConfiguration::new().with_bundled_translations("po").with_debug_info(debug);
    slint_build::compile_with_config("ui/app.slint", config).expect("compile ui/app.slint");
}
