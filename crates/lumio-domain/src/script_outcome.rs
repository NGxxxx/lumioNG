//! How a script Run's outcome is displayed. Port of `scriptOutcome.ts`.
//!
//! The outcome types themselves live in `lumio-core::script::outcome` (the domain crate cannot
//! depend on core); callers map `ResultDisplay`'s variant to [`ResultKind`] and pass whether a
//! provenance is present.

use crate::doc::Doc;

/// The variant of core's `ResultDisplay`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultKind {
    Docs,
    CursorQuery,
    Value,
    Ack,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayMode {
    GridEditable,
    GridReadonly,
    Ack,
    Value,
    None,
}

pub fn display_mode(result: ResultKind, has_provenance: bool) -> DisplayMode {
    match result {
        ResultKind::Docs | ResultKind::CursorQuery if has_provenance => DisplayMode::GridEditable,
        ResultKind::Docs | ResultKind::CursorQuery => DisplayMode::GridReadonly,
        ResultKind::Ack => DisplayMode::Ack,
        ResultKind::Value => DisplayMode::Value,
        ResultKind::None => DisplayMode::None,
    }
}

/// Parses Canonical ExtJSON rows. JS threw on a malformed row; here the first error is returned.
pub fn parse_rows<S: AsRef<str>>(rows: &[S]) -> Result<Vec<Doc>, serde_json::Error> {
    rows.iter().map(|s| serde_json::from_str::<Doc>(s.as_ref())).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultViewMode {
    Grid,
    Tree,
    Console,
    Explain,
}

/// The result view after a run: console-only output jumps to Console; otherwise leaving
/// Console/Explain lands on Grid, and an existing Grid/Tree choice is kept.
pub fn next_result_view(current: ResultViewMode, mode: DisplayMode, has_console_output: bool) -> ResultViewMode {
    if mode == DisplayMode::None && has_console_output {
        return ResultViewMode::Console;
    }
    match current {
        ResultViewMode::Console | ResultViewMode::Explain => ResultViewMode::Grid,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use DisplayMode as D;
    use ResultViewMode as V;

    #[test]
    fn docs_with_provenance_is_grid_editable() {
        assert_eq!(display_mode(ResultKind::Docs, true), D::GridEditable);
    }
    #[test]
    fn docs_without_provenance_is_grid_readonly() {
        assert_eq!(display_mode(ResultKind::Docs, false), D::GridReadonly);
    }
    #[test]
    fn ack_value_none_map_through() {
        assert_eq!(display_mode(ResultKind::Ack, false), D::Ack);
        assert_eq!(display_mode(ResultKind::Value, false), D::Value);
        assert_eq!(display_mode(ResultKind::None, false), D::None);
    }
    #[test]
    fn cursor_query_with_provenance_is_grid_editable() {
        assert_eq!(display_mode(ResultKind::CursorQuery, true), D::GridEditable);
    }
    #[test]
    fn cursor_query_without_provenance_is_grid_readonly() {
        assert_eq!(display_mode(ResultKind::CursorQuery, false), D::GridReadonly);
    }

    #[test]
    fn parses_ext_json_rows() {
        let rows = parse_rows(&[r#"{"a":1}"#]).unwrap();
        assert_eq!(serde_json::Value::Object(rows[0].clone()), json!({"a": 1}));
        assert!(parse_rows(&["{"]).is_err());
    }

    #[test]
    fn console_only_output_jumps_to_console() {
        for cur in [V::Grid, V::Tree, V::Console] {
            assert_eq!(next_result_view(cur, D::None, true), V::Console);
        }
    }
    #[test]
    fn leaving_console_on_a_docs_result_lands_on_grid() {
        assert_eq!(next_result_view(V::Console, D::GridEditable, false), V::Grid);
        assert_eq!(next_result_view(V::Console, D::GridReadonly, false), V::Grid);
    }
    #[test]
    fn leaving_console_on_an_ack_or_value_result_lands_on_grid() {
        assert_eq!(next_result_view(V::Console, D::Ack, false), V::Grid);
        assert_eq!(next_result_view(V::Console, D::Value, false), V::Grid);
    }
    #[test]
    fn grid_or_tree_with_docs_keeps_the_current_choice() {
        assert_eq!(next_result_view(V::Grid, D::GridEditable, false), V::Grid);
        assert_eq!(next_result_view(V::Tree, D::GridEditable, false), V::Tree);
        assert_eq!(next_result_view(V::Tree, D::GridReadonly, false), V::Tree);
    }
    #[test]
    fn none_without_console_output_leaves_the_view_unchanged() {
        assert_eq!(next_result_view(V::Grid, D::None, false), V::Grid);
        assert_eq!(next_result_view(V::Tree, D::None, false), V::Tree);
    }
    #[test]
    fn leaving_explain_always_lands_on_grid() {
        for m in [D::GridEditable, D::GridReadonly, D::None] {
            assert_eq!(next_result_view(V::Explain, m, false), V::Grid);
        }
    }
}
