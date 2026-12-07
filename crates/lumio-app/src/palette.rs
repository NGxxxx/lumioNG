//! Ranking and grouping for the command palette (port of `legacy/web/src/lib/domain/palette.ts`).
//! Pure: no Slint. Lives in lumio-app for now (lumio-domain belongs to another work stream); it can
//! move there unchanged.
//!
//! Indices are in `char`s (JS used UTF-16 units; identical for the BMP, which covers labels).

use unicode_normalization::char::{decompose_canonical, is_combining_mark};

/// One row the palette can show.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PaletteItem {
    pub id: String,
    /// Section heading.
    pub group: String,
    pub label: String,
    /// Muted secondary text.
    pub detail: String,
    /// Extra text that matches but is never shown.
    pub keywords: String,
    pub shortcut: String,
    pub disabled: bool,
}

/// Half-open `[start, end)` char spans of the label that matched.
pub type Range = (usize, usize);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteMatch {
    pub item: PaletteItem,
    pub score: i32,
    pub ranges: Vec<Range>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteGroup {
    pub group: String,
    pub matches: Vec<PaletteMatch>,
}

/// One char folded for matching: lower case, diacritics stripped ("chay" finds "Chạy"), đ → d.
/// Always one char, so folded indices stay aligned with the label.
fn fold_char(c: char) -> char {
    if c == 'đ' || c == 'Đ' {
        return 'd';
    }
    let mut base: Vec<char> = Vec::with_capacity(2);
    decompose_canonical(c, |d| {
        if !is_combining_mark(d) {
            base.push(d)
        }
    });
    let b = if base.len() == 1 { base[0] } else { c };
    let mut lower = b.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(l), None) => l,
        _ => b,
    }
}

pub fn fold(s: &str) -> Vec<char> {
    s.chars().map(fold_char).collect()
}

fn is_boundary(t: &[char], i: usize) -> bool {
    i == 0 || matches!(t[i - 1], ' ' | '\t' | '\n' | '.' | '/' | '_' | '-' | '·' | ':' | '(' | ')' | '[' | ']')
}

fn find_from(t: &[char], q: &[char], from: usize) -> Option<usize> {
    if q.len() > t.len() {
        return None;
    }
    (from..=t.len() - q.len()).find(|&i| t[i..i + q.len()] == *q)
}

/// Scores `text` against `query`; `None` when the query's characters do not all appear in order.
/// Contiguous matches beat scattered ones; a match at the start of the text or of a word scores
/// higher; shorter texts win ties.
pub fn match_text(text: &str, query: &str) -> Option<(i32, Vec<Range>)> {
    let q = fold(query.trim());
    if q.is_empty() {
        return Some((0, Vec::new()));
    }
    let t = fold(text);
    let len_penalty = t.len().min(200) as i32;

    if let Some(idx) = find_from(&t, &q, 0) {
        // Prefer an occurrence that starts a word over the first raw occurrence.
        let mut at = idx;
        let mut i = Some(idx);
        while let Some(p) = i {
            if is_boundary(&t, p) {
                at = p;
                break;
            }
            i = find_from(&t, &q, p + 1);
        }
        let bonus = if at == 0 {
            300
        } else if is_boundary(&t, at) {
            150
        } else {
            0
        };
        return Some((1000 + bonus - len_penalty, vec![(at, at + q.len())]));
    }

    // Subsequence: greedy left to right, merging adjacent hits.
    let mut ranges: Vec<Range> = Vec::new();
    let mut ti = 0;
    let mut bonus = 0;
    for &ch in &q {
        if ch == ' ' {
            continue;
        }
        while ti < t.len() && t[ti] != ch {
            ti += 1;
        }
        if ti == t.len() {
            return None;
        }
        if is_boundary(&t, ti) {
            bonus += 20;
        }
        match ranges.last_mut() {
            Some(last) if last.1 == ti => last.1 = ti + 1,
            _ => ranges.push((ti, ti + 1)),
        }
        ti += 1;
    }
    Some((500 + bonus - ranges.len() as i32 * 25 - len_penalty, ranges))
}

/// Lifts a "recent" item over an equally matching one, never over a better tier.
pub const RECENT_BOOST: i32 = 120;

/// Ranks enabled items against `query`: the label first (with highlight ranges), then detail and
/// keywords (lower score, no highlights). An empty query keeps the items' own order.
pub fn filter_palette(items: &[PaletteItem], query: &str, limit: usize) -> Vec<PaletteMatch> {
    let enabled = items.iter().filter(|it| !it.disabled);
    if query.trim().is_empty() {
        return enabled.take(limit).map(|item| PaletteMatch { item: item.clone(), score: 0, ranges: Vec::new() }).collect();
    }
    let boost = |it: &PaletteItem| if it.id.starts_with("recent:") { RECENT_BOOST } else { 0 };
    let mut out: Vec<(PaletteMatch, usize)> = Vec::new();
    for (i, item) in enabled.enumerate() {
        if let Some((score, ranges)) = match_text(&item.label, query) {
            out.push((PaletteMatch { item: item.clone(), score: score + boost(item), ranges }, i));
            continue;
        }
        let extra = [item.detail.as_str(), item.keywords.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ");
        if !extra.is_empty() {
            if let Some((score, _)) = match_text(&extra, query) {
                out.push((PaletteMatch { item: item.clone(), score: score - 400 + boost(item), ranges: Vec::new() }, i));
            }
        }
    }
    out.sort_by(|a, b| b.0.score.cmp(&a.0.score).then(a.1.cmp(&b.1)));
    out.into_iter().take(limit).map(|(m, _)| m).collect()
}

/// Buckets ranked matches into sections, ordered by each section's best match.
pub fn group_matches(matches: Vec<PaletteMatch>) -> Vec<PaletteGroup> {
    let mut groups: Vec<PaletteGroup> = Vec::new();
    for m in matches {
        match groups.iter_mut().find(|g| g.group == m.item.group) {
            Some(g) => g.matches.push(m),
            None => groups.push(PaletteGroup { group: m.item.group.clone(), matches: vec![m] }),
        }
    }
    groups
}

/// Splits `label` into `(text, highlighted)` pieces (ranges sorted, non-overlapping).
pub fn split_by_ranges(label: &str, ranges: &[Range]) -> Vec<(String, bool)> {
    let chars: Vec<char> = label.chars().collect();
    let mut parts = Vec::new();
    let mut pos = 0;
    for &(s, e) in ranges {
        let (s, e) = (s.min(chars.len()), e.min(chars.len()));
        if s > pos {
            parts.push((chars[pos..s].iter().collect(), false));
        }
        parts.push((chars[s..e].iter().collect(), true));
        pos = e;
    }
    if pos < chars.len() {
        parts.push((chars[pos..].iter().collect(), false));
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, group: &str, label: &str) -> PaletteItem {
        PaletteItem { id: id.into(), group: group.into(), label: label.into(), ..Default::default() }
    }

    #[test]
    fn folding_strips_vietnamese_diacritics_and_keeps_length() {
        assert_eq!(fold("Chạy Đơn").iter().collect::<String>(), "chay don");
        assert_eq!(fold("Ặ").len(), 1);
    }

    #[test]
    fn prefix_beats_word_start_beats_mid_word_beats_subsequence() {
        let p = match_text("Theme dark", "the").unwrap().0;
        let w = match_text("Dark theme", "the").unwrap().0;
        let m = match_text("Lathe", "the").unwrap().0;
        let s = match_text("The handle", "thd").unwrap().0;
        assert!(p > w && w > m && m > s, "{p} {w} {m} {s}");
        assert_eq!(match_text("abc", "x"), None);
        assert_eq!(match_text("Lathe", "the").unwrap().1, vec![(2, 5)]);
    }

    #[test]
    fn subsequence_ranges_merge_adjacent_hits() {
        assert_eq!(match_text("session manager", "sesm").unwrap().1, vec![(0, 3), (8, 9)]);
    }

    #[test]
    fn diacritic_free_query_finds_vietnamese_labels() {
        assert!(match_text("Chạy truy vấn", "chay").is_some());
    }

    #[test]
    fn filter_ranks_skips_disabled_and_falls_back_to_keywords() {
        let mut items = vec![item("a", "g", "About"), item("b", "g", "Quit"), item("c", "g", "Dark theme")];
        items[1].keywords = "exit close".into();
        items.push(PaletteItem { disabled: true, ..item("d", "g", "Aboutish") });
        let r = filter_palette(&items, "exit", 60);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].item.id, "b");
        assert!(r[0].ranges.is_empty());
        let r = filter_palette(&items, "", 60);
        assert_eq!(r.iter().map(|m| m.item.id.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
    }

    #[test]
    fn groups_follow_their_best_match_and_split_highlights() {
        let m = filter_palette(&[item("x", "Views", "Dark theme"), item("y", "Commands", "Theme")], "theme", 60);
        let g = group_matches(m);
        assert_eq!(g[0].group, "Commands");
        assert_eq!(split_by_ranges("Dark theme", &[(5, 10)]), vec![("Dark ".into(), false), ("theme".into(), true)]);
    }
}
