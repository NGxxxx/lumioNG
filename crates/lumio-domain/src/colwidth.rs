//! Column widths (initial sizing, pinning) and horizontal virtualization. Port of `colwidth.ts`.
//! Widths are logical pixels as `f32` (Slint lengths).
use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::doc::Doc;
use crate::extjson::describe_value;
use crate::js_compat::{longer_than_utf16, utf16_len};
use crate::schema::{get_by_segments, ColumnField};

/// Approximate px per character at the grid font size.
// ASSUMPTION: kept from the web app (13px UI font); re-tune once the Slint font is chosen.
const CHAR_PX: f32 = 7.0;
/// Cell horizontal padding + a little breathing room.
const PAD_PX: f32 = 20.0;
/// Chars reserved in the header for the type badge.
const BADGE_CHARS: usize = 6;

pub const MIN_COL_W: f32 = 48.0;
pub const MAX_COL_W: f32 = 480.0;

/// Docs scanned to size columns: a leading sample gives effectively the same widths as a full scan.
pub const COLWIDTH_SAMPLE: usize = 200;

/// Any length past this already hits `MAX_COL_W`; capping avoids measuring multi-MB strings.
const LEN_CAP: usize = 1000;

/// Clamp + round a pixel width into the allowed column range.
pub fn clamp_width(px: f32) -> f32 {
    // JS Math.round: half rounds up.
    (px + 0.5).floor().clamp(MIN_COL_W, MAX_COL_W)
}

fn display_len(v: &Value) -> usize {
    match v {
        Value::String(s) if longer_than_utf16(s, LEN_CAP) => LEN_CAP,
        Value::String(s) => utf16_len(s),
        _ => utf16_len(&describe_value(v).display),
    }
}

/// Initial width per column from the longer of its header label and its longest displayed value
/// in the first `COLWIDTH_SAMPLE` docs. Character-count based: no text measurement.
pub fn compute_column_widths(fields: &[ColumnField], docs: &[Doc]) -> HashMap<String, f32> {
    let sample = &docs[..docs.len().min(COLWIDTH_SAMPLE)];
    let mut widths = HashMap::with_capacity(fields.len());
    for f in fields {
        let header_len = utf16_len(&f.path) + if f.ty.is_some() { BADGE_CHARS } else { 0 };
        let segs: Vec<&str> = f.path.split('.').collect();
        let content_len = sample.iter().filter_map(|d| get_by_segments(d, &segs)).map(display_len).max().unwrap_or(0);
        widths.insert(f.path.clone(), clamp_width(header_len.max(content_len) as f32 * CHAR_PX + PAD_PX));
    }
    widths
}

/// Sticky left offset of each pinned path; pinned columns render first, in display order, after the row-number column.
pub fn pinned_offsets<S: AsRef<str>>(
    paths: &[S],
    widths: &HashMap<String, f32>,
    pinned: &HashSet<String>,
    rownum_w: f32,
    fallback_w: f32,
) -> HashMap<String, f32> {
    let mut out = HashMap::new();
    let mut left = rownum_w;
    for p in paths.iter().map(AsRef::as_ref).filter(|p| pinned.contains(*p)) {
        out.insert(p.to_string(), left);
        left += widths.get(p).copied().unwrap_or(fallback_w);
    }
    out
}

/// Display order with pinned columns first; relative order kept on both sides.
pub fn pinned_first<T: Clone>(cols: &[T], pinned: &HashSet<String>, path: impl Fn(&T) -> &str) -> Vec<T> {
    let (mut front, back): (Vec<T>, Vec<T>) = cols.iter().cloned().partition(|c| pinned.contains(path(c)));
    front.extend(back);
    front
}

/// Rendered column range and the total width of the skipped columns on each side (spacers).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColumnWindow {
    /// First rendered column (inclusive).
    pub start: usize,
    /// Last rendered column (exclusive).
    pub end: usize,
    pub before: f32,
    pub after: f32,
}

/// Horizontal virtualization: columns overlapping `[offset, offset + viewport)` widened by
/// `overscan` px each side. `must_include` (e.g. the column being edited) is always kept.
pub fn column_window(
    widths: &[f32],
    offset: f32,
    viewport: f32,
    overscan: f32,
    must_include: Option<usize>,
) -> ColumnWindow {
    let lo = (offset - overscan).max(0.0);
    let hi = offset + viewport + overscan;
    let (mut start, mut end) = (widths.len(), 0);
    let mut x = 0.0;
    for (i, w) in widths.iter().enumerate() {
        let next = x + w;
        if next > lo && x < hi {
            start = start.min(i);
            end = i + 1;
        }
        x = next;
    }
    if start > end {
        start = 0;
        end = 0;
    }
    if let Some(m) = must_include.filter(|m| *m < widths.len()) {
        start = start.min(m);
        end = end.max(m + 1);
    }
    let before: f32 = widths[..start].iter().sum();
    let span: f32 = widths[start..end].iter().sum();
    ColumnWindow { start, end, before, after: x - before - span }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extjson::BsonType;
    use serde_json::json;

    fn docs(vs: Vec<Value>) -> Vec<Doc> {
        vs.into_iter().map(|v| v.as_object().unwrap().clone()).collect()
    }
    fn typed(path: &str) -> ColumnField {
        ColumnField { path: path.into(), ty: Some(BsonType::String), ..Default::default() }
    }
    fn map(pairs: &[(&str, f32)]) -> HashMap<String, f32> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }
    fn set(v: &[&str]) -> HashSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    // clampWidth
    #[test]
    fn clamp_below_min() {
        assert_eq!(clamp_width(10.0), MIN_COL_W);
    }
    #[test]
    fn clamp_above_max() {
        assert_eq!(clamp_width(10000.0), MAX_COL_W);
    }
    #[test]
    fn clamp_rounds_in_range() {
        assert_eq!(clamp_width(100.4), 100.0);
    }

    // computeColumnWidths
    #[test]
    fn content_drives_width() {
        let w = compute_column_widths(&[typed("name")], &docs(vec![json!({"name": "Alice"}), json!({"name": "a much longer display value"})]));
        assert_eq!(w["name"], 209.0); // 27*7+20
    }
    #[test]
    fn header_drives_width() {
        let w = compute_column_widths(&[typed("description")], &docs(vec![json!({"description": "x"})]));
        assert_eq!(w["description"], 139.0); // (11+6)*7+20
    }
    #[test]
    fn empty_docs_header_only_clamped() {
        assert_eq!(compute_column_widths(&[ColumnField::new("id")], &[])["id"], MIN_COL_W);
    }
    #[test]
    fn long_content_capped() {
        let w = compute_column_widths(&[ColumnField::new("blob")], &docs(vec![json!({"blob": "x".repeat(200)})]));
        assert_eq!(w["blob"], MAX_COL_W);
    }
    #[test]
    fn missing_values_ignored() {
        let w = compute_column_widths(&[ColumnField::new("maybe")], &docs(vec![json!({"other": 1}), json!({"maybe": "hi"})]));
        assert_eq!(w["maybe"], 55.0);
    }
    #[test]
    fn only_first_sample_docs_scanned() {
        let mut d: Vec<Value> = (0..COLWIDTH_SAMPLE).map(|_| json!({"v": "x"})).collect();
        d.push(json!({"v": "y".repeat(300)}));
        assert_eq!(compute_column_widths(&[ColumnField::new("v")], &docs(d))["v"], MIN_COL_W);
    }

    // pinnedOffsets
    #[test]
    fn pinned_single_after_rownum() {
        assert_eq!(pinned_offsets(&["a", "b", "c"], &map(&[("a", 100.0), ("b", 50.0)]), &set(&["b"]), 42.0, 160.0), map(&[("b", 42.0)]));
    }
    #[test]
    fn pinned_second_offset() {
        let w = map(&[("a", 100.0), ("b", 50.0), ("c", 70.0)]);
        assert_eq!(pinned_offsets(&["a", "b", "c"], &w, &set(&["c", "a"]), 42.0, 160.0), map(&[("a", 42.0), ("c", 142.0)]));
    }
    #[test]
    fn pinned_missing_width_fallback() {
        assert_eq!(pinned_offsets(&["a", "b"], &map(&[]), &set(&["a", "b"]), 10.0, 160.0), map(&[("a", 10.0), ("b", 170.0)]));
    }
    #[test]
    fn nothing_pinned() {
        assert!(pinned_offsets(&["a"], &map(&[]), &set(&[]), 42.0, 160.0).is_empty());
    }

    // pinnedFirst
    #[test]
    fn pinned_first_moves_to_front() {
        let cols = ["a", "b", "c", "d"];
        assert_eq!(pinned_first(&cols, &set(&["c", "a"]), |c| c), ["a", "c", "b", "d"]);
    }
    #[test]
    fn pinned_first_none_pinned() {
        assert_eq!(pinned_first(&["a", "b"], &set(&[]), |c| c), ["a", "b"]);
    }

    // columnWindow
    fn w100() -> Vec<f32> {
        vec![100.0; 100]
    }
    fn win(start: usize, end: usize, before: f32, after: f32) -> ColumnWindow {
        ColumnWindow { start, end, before, after }
    }
    #[test]
    fn window_viewport_plus_overscan() {
        assert_eq!(column_window(&w100(), 1000.0, 500.0, 200.0, None), win(8, 17, 800.0, 8300.0));
    }
    #[test]
    fn window_clamps_edges() {
        assert_eq!(column_window(&w100(), 0.0, 300.0, 100.0, None), win(0, 4, 0.0, 9600.0));
        assert_eq!(column_window(&w100(), 9800.0, 300.0, 100.0, None), win(97, 100, 9700.0, 0.0));
    }
    #[test]
    fn window_negative_offset() {
        assert_eq!(column_window(&w100(), -250.0, 300.0, 0.0, None), win(0, 1, 0.0, 9900.0));
    }
    #[test]
    fn window_must_include() {
        assert_eq!(column_window(&w100(), 1000.0, 500.0, 0.0, Some(2)), win(2, 15, 200.0, 8500.0));
        assert_eq!(column_window(&w100(), 1000.0, 500.0, 0.0, Some(50)), win(10, 51, 1000.0, 4900.0));
    }
    #[test]
    fn window_uneven_widths() {
        assert_eq!(column_window(&[50.0, 300.0, 50.0, 50.0], 60.0, 100.0, 0.0, None), win(1, 2, 50.0, 100.0));
    }
    #[test]
    fn window_empty() {
        assert_eq!(column_window(&[], 0.0, 500.0, 100.0, None), win(0, 0, 0.0, 0.0));
    }
}
