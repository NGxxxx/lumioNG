//! Native file dialogs through `rfd`.
//! On Linux `rfd` talks to the XDG desktop portal over D-Bus (no GTK). Every function returns
//! `None` when the user cancels or no dialog could be shown; the screens keep a typed path field
//! as the fallback.

/// Whether a native picker exists in this build (the Browse buttons are hidden otherwise).
pub const AVAILABLE: bool = true;

const IMPORT_EXTENSIONS: [&str; 5] = ["json", "jsonl", "bson", "sql", "csv"];

/// One file (`multiple: false`) or several, filtered to the importable extensions.
pub async fn pick_import_files(multiple: bool) -> Option<Vec<String>> {
    let d = rfd::AsyncFileDialog::new().add_filter("JSON / JSONL / BSON / SQL / CSV", &IMPORT_EXTENSIONS);
    let files = if multiple { d.pick_files().await? } else { vec![d.pick_file().await?] };
    Some(files.into_iter().map(|f| f.path().to_string_lossy().into_owned()).collect())
}

pub async fn pick_folder() -> Option<String> {
    let f = rfd::AsyncFileDialog::new().pick_folder().await?;
    Some(f.path().to_string_lossy().into_owned())
}

/// Save dialog with `default_name` and a filter for `ext`.
pub async fn save_file(default_name: String, ext: String) -> Option<String> {
    let f = rfd::AsyncFileDialog::new().set_file_name(default_name).add_filter(ext.to_uppercase(), &[ext.as_str()]).save_file().await?;
    Some(f.path().to_string_lossy().into_owned())
}
