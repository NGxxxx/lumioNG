//! Shared result shape of the editor completion sources (`query_complete`, `pipeline_complete`).
//!
//! Positions are CHAR offsets into the full editor text (what `lumio-editor` uses), never bytes.
//! A host `CompletionSource` maps an item 1:1: `label`/`detail` as shown, `apply` inserted over
//! `from..to`, and `snippet == true` means `apply` is a CodeMirror-style template (`find(${})`).

use crate::mongo_ops::OpEntry;

/// One suggestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    pub detail: Option<String>,
    /// Text inserted over the replace range. Equals `label` unless `snippet`.
    pub apply: String,
    /// `apply` is a snippet template (`${}` marks the caret), e.g. `find(${})`.
    pub snippet: bool,
}

impl CompletionItem {
    pub fn plain(label: impl Into<String>, detail: Option<&str>) -> Self {
        let label = label.into();
        Self { apply: label.clone(), label, detail: detail.map(Into::into), snippet: false }
    }
    /// A method call: inserts `label(` + `)` with the caret between the parentheses.
    pub fn method(label: impl Into<String>, detail: Option<&str>) -> Self {
        let label = label.into();
        Self { apply: format!("{label}(${{}})"), label, detail: detail.map(Into::into), snippet: true }
    }
    pub fn from_op(op: &OpEntry) -> Self {
        Self::plain(op.label, op.detail)
    }
}

/// Byte offset of char offset `pos` (clamped to the end of `text`).
pub(crate) fn char_to_byte(text: &str, pos: usize) -> usize {
    text.char_indices().nth(pos).map_or(text.len(), |(b, _)| b)
}

/// Char offset of byte offset `b` (must be a char boundary).
pub(crate) fn byte_to_char(text: &str, b: usize) -> usize {
    text[..b].chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_items_are_snippets() {
        let m = CompletionItem::method("find", Some("query"));
        assert_eq!(m.apply, "find(${})");
        assert!(m.snippet);
        let p = CompletionItem::plain("orders", None);
        assert_eq!((p.apply.as_str(), p.snippet), ("orders", false));
    }

    #[test]
    fn offsets_convert_between_chars_and_bytes() {
        let t = "tìm x";
        assert_eq!(char_to_byte(t, 2), 3);
        assert_eq!(char_to_byte(t, 99), t.len());
        assert_eq!(byte_to_char(t, 3), 2);
    }
}
