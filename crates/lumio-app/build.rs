fn main() {
    // The Slint UI is compiled by the lumio-ui crate (its build.rs); only the Windows icon is left here.
    let manifest = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    windows_icon(&manifest);
}

/// The .exe icon (Explorer, taskbar, shortcuts): `assets/icons/icon.ico`, the file `Packager.toml`
/// ships. Native Windows builds only (the build dependency is `cfg(windows)`); cross builds from
/// another OS skip it.
#[cfg(windows)]
fn windows_icon(manifest: &std::path::Path) {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let ico = manifest.join("../../assets/icons/icon.ico");
    println!("cargo:rerun-if-changed={}", ico.display());
    let mut res = winresource::WindowsResource::new();
    res.set_icon(&ico.to_string_lossy());
    res.compile().expect("embed the Windows icon");
}

#[cfg(not(windows))]
fn windows_icon(_manifest: &std::path::Path) {}
