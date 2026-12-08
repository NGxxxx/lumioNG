//! `SuggestInput` support (port of `SuggestInput.svelte`'s filtering): the suggestion filter the Slint
//! widget calls, and helpers that build suggestion models (collection names, field names, field
//! paths with type + presence for the builder's FieldPicker).

use lumio_domain::field_info::FieldInfo;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::{AppWindow, SuggestItem, SuggestUtil};

/// Suggestions whose label starts with the trimmed `query` (case-insensitive); all of them when
/// the query is empty (0.6.0 `filtered`).
pub fn filter<'a>(items: impl IntoIterator<Item = &'a SuggestItem>, query: &str) -> Vec<SuggestItem> {
    let q = query.trim().to_lowercase();
    items.into_iter().filter(|s| q.is_empty() || s.label.to_lowercase().starts_with(&q)).cloned().collect()
}

/// Installs the filter behind `SuggestUtil.filter` (idempotent; every screen using a SuggestInput
/// calls it while wiring).
pub fn init(ui: &AppWindow) {
    ui.global::<SuggestUtil>().on_filter(|items, query| {
        let all: Vec<SuggestItem> = items.iter().collect();
        ModelRc::new(VecModel::from(filter(&all, &query)))
    });
}

/// Plain labels (collection names, field names) as a suggestion model.
pub fn labels<S: AsRef<str>>(names: &[S]) -> ModelRc<SuggestItem> {
    ModelRc::new(VecModel::from(
        names.iter().map(|n| SuggestItem { label: SharedString::from(n.as_ref()), detail: SharedString::new() }).collect::<Vec<_>>(),
    ))
}

/// FieldPicker detail: `type · NN%` (presence omitted when unknown), as the 0.6.0 datalist.
pub fn field_detail(f: &FieldInfo) -> String {
    match f.presence {
        Some(p) => format!("{} · {}%", f.ty.as_str(), (p * 100.0).round()),
        None => f.ty.as_str().to_string(),
    }
}

/// Builder field paths as suggestions (path + type / presence).
pub fn fields(infos: &[FieldInfo]) -> ModelRc<SuggestItem> {
    ModelRc::new(VecModel::from(
        infos.iter().map(|f| SuggestItem { label: f.path.as_str().into(), detail: field_detail(f).into() }).collect::<Vec<_>>(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumio_domain::field_info::ChipValueType;

    fn item(l: &str) -> SuggestItem {
        SuggestItem { label: l.into(), detail: SharedString::new() }
    }

    // SuggestInput.svelte `filtered`
    #[test]
    fn filters_by_case_insensitive_prefix_and_keeps_all_for_an_empty_query() {
        let all = [item("orders"), item("Owners"), item("users")];
        let names = |q: &str| filter(&all, q).iter().map(|s| s.label.to_string()).collect::<Vec<_>>();
        assert_eq!(names(""), ["orders", "Owners", "users"]);
        assert_eq!(names("  "), ["orders", "Owners", "users"]);
        assert_eq!(names("o"), ["orders", "Owners"]);
        assert_eq!(names("OW "), ["Owners"]);
        assert_eq!(names("x"), Vec::<String>::new());
        assert_eq!(names("rders"), Vec::<String>::new(), "prefix, not substring");
    }

    #[test]
    fn field_detail_shows_type_and_presence() {
        let f = |p| FieldInfo { path: "a".into(), ty: ChipValueType::Number, presence: p, indexed: false };
        assert_eq!(field_detail(&f(Some(0.756))), "number · 76%");
        assert_eq!(field_detail(&f(None)), "number");
        assert_eq!(labels(&["x"]).row_count(), 1);
    }
}
