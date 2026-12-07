//! Ranking/grouping for the command palette. Port of `palette.ts`.
//! Match ranges are **char** indices into the label (JS used UTF-16 units); `split_by_ranges`
//! takes the same units, so highlighting is unchanged.
use serde_json::{json, Value};
use unicode_normalization::char::{decompose_canonical, is_combining_mark};

use crate::js::trim;
use crate::js_compat::{clip_utf16, stringify};

/// One row the palette can show. `group` is the section heading; `detail` is muted secondary text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PaletteItem {
    pub id: String,
    pub group: String,
    pub label: String,
    pub detail: Option<String>,
    /// Extra text that matches but is never shown (synonyms, the English name of a command…).
    pub keywords: Option<String>,
    pub shortcut: Option<String>,
    pub disabled: bool,
}

/// Half-open `[start, end)` char spans of the label that matched.
pub type Range = (usize, usize);

#[derive(Debug, Clone, PartialEq)]
pub struct PaletteMatch {
    pub item: PaletteItem,
    pub score: i64,
    pub ranges: Vec<Range>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PaletteGroup {
    pub group: String,
    pub matches: Vec<PaletteMatch>,
}

/// One char folded for matching: lower-case, diacritics stripped, đ → d. Always one char, so
/// folded indices stay aligned with the displayed label.
fn fold_char(c: char) -> char {
    if c == 'đ' || c == 'Đ' {
        return 'd';
    }
    let mut base = Vec::new();
    decompose_canonical(c, |d| {
        if !is_combining_mark(d) {
            base.push(d);
        }
    });
    let b = if base.len() == 1 { base[0] } else { c };
    let mut lower = b.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(l), None) => l,
        _ => b,
    }
}

/// `s` folded char by char (see `fold_char`).
pub fn fold(s: &str) -> String {
    s.chars().map(fold_char).collect()
}

fn is_boundary(s: &[char], i: usize) -> bool {
    i == 0 || {
        let p = s[i - 1];
        p.is_whitespace() || matches!(p, '.' | '/' | '_' | '-' | '·' | ':' | '(' | ')' | '[' | ']')
    }
}

fn find_from(t: &[char], q: &[char], from: usize) -> Option<usize> {
    if q.len() > t.len() {
        return None;
    }
    (from..=t.len() - q.len()).find(|&i| t[i..i + q.len()] == *q)
}

/// A match of `query` in `text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextMatch {
    pub score: i64,
    pub ranges: Vec<Range>,
}

/// Scores `text` against `query`; `None` when the query's characters don't all appear in order.
/// Contiguous matches beat scattered ones; a match at the start of the text or of a word scores
/// higher; shorter texts win ties.
pub fn match_text(text: &str, query: &str) -> Option<TextMatch> {
    let q: Vec<char> = fold(trim(query)).chars().collect();
    if q.is_empty() {
        return Some(TextMatch { score: 0, ranges: vec![] });
    }
    let t: Vec<char> = fold(text).chars().collect();
    let len_penalty = t.len().min(200) as i64;

    if let Some(idx) = find_from(&t, &q, 0) {
        // Prefer an occurrence that starts a word over the first raw occurrence.
        let mut at = idx;
        let mut i = Some(idx);
        while let Some(j) = i {
            if is_boundary(&t, j) {
                at = j;
                break;
            }
            i = find_from(&t, &q, j + 1);
        }
        let bonus = if at == 0 {
            300
        } else if is_boundary(&t, at) {
            150
        } else {
            0
        };
        return Some(TextMatch { score: 1000 + bonus - len_penalty, ranges: vec![(at, at + q.len())] });
    }

    // Subsequence: greedy left-to-right, merging adjacent hits into ranges.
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
    Some(TextMatch { score: 500 + bonus - ranges.len() as i64 * 25 - len_penalty, ranges })
}

/// Added to the score of "recent"-group items: lifts a recent item over an equally-matching one
/// but never over a match one tier better (tiers differ by 150 / ~500).
pub const RECENT_BOOST: i64 = 120;

/// Default result cap.
pub const PALETTE_LIMIT: usize = 60;

/// Ranks enabled items against `query`. The label is matched first (with ranges); `detail` and
/// `keywords` can still surface an item, lower and without ranges. An empty query keeps item order.
pub fn filter_palette(items: &[PaletteItem], query: &str, limit: usize) -> Vec<PaletteMatch> {
    let enabled = items.iter().filter(|it| !it.disabled);
    if trim(query).is_empty() {
        return enabled.take(limit).map(|item| PaletteMatch { item: item.clone(), score: 0, ranges: vec![] }).collect();
    }
    let boost = |it: &PaletteItem| if it.id.starts_with("recent:") { RECENT_BOOST } else { 0 };
    let mut out: Vec<PaletteMatch> = Vec::new();
    for item in enabled {
        if let Some(m) = match_text(&item.label, query) {
            out.push(PaletteMatch { item: item.clone(), score: m.score + boost(item), ranges: m.ranges });
            continue;
        }
        let extra: Vec<&str> = [item.detail.as_deref(), item.keywords.as_deref()].into_iter().flatten().filter(|s| !s.is_empty()).collect();
        if extra.is_empty() {
            continue;
        }
        if let Some(m) = match_text(&extra.join(" "), query) {
            out.push(PaletteMatch { item: item.clone(), score: m.score - 400 + boost(item), ranges: vec![] });
        }
    }
    out.sort_by_key(|m| std::cmp::Reverse(m.score)); // stable: ties keep item order
    out.truncate(limit);
    out
}

/// Buckets ranked matches into sections, ordered by each section's first (best) match.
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

/// Splits `label` into `(text, hit)` pieces (ranges sorted, non-overlapping, in chars).
pub fn split_by_ranges(label: &str, ranges: &[Range]) -> Vec<(String, bool)> {
    let chars: Vec<char> = label.chars().collect();
    let slice = |a: usize, b: usize| chars[a.min(chars.len())..b.min(chars.len())].iter().collect::<String>();
    let mut parts = Vec::new();
    let mut pos = 0;
    for &(s, e) in ranges {
        if s > pos {
            parts.push((slice(pos, s), false));
        }
        parts.push((slice(s, e), true));
        pos = e;
    }
    if pos < chars.len() {
        parts.push((slice(pos, chars.len()), false));
    }
    parts
}

/// What a namespace palette item points at, decoded from its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceTarget {
    pub db: String,
    pub coll: Option<String>,
}

const NS_PREFIX: &str = "ns:";

/// Palette items for every database and collection: collection rows first, then database rows.
/// `databases` is (name, collections).
pub fn namespace_palette_items(databases: &[(String, Vec<String>)], databases_group: &str, collections_group: &str) -> Vec<PaletteItem> {
    let colls = databases.iter().flat_map(|(db, cs)| {
        cs.iter().map(move |c| PaletteItem {
            id: format!("{NS_PREFIX}{}", stringify(&json!([db, c]))),
            group: collections_group.to_string(),
            label: c.clone(),
            detail: Some(db.clone()),
            keywords: Some(format!("{db}.{c}")),
            ..PaletteItem::default()
        })
    });
    let dbs = databases.iter().map(|(db, _)| PaletteItem {
        id: format!("{NS_PREFIX}{}", stringify(&json!([db, null]))),
        group: databases_group.to_string(),
        label: db.clone(),
        ..PaletteItem::default()
    });
    colls.chain(dbs).collect()
}

/// Decodes an id made by `namespace_palette_items`; `None` for any other id.
pub fn parse_namespace_id(id: &str) -> Option<NamespaceTarget> {
    let v: Value = serde_json::from_str(id.strip_prefix(NS_PREFIX)?).ok()?;
    let a = v.as_array()?;
    let db = a.first()?.as_str()?.to_string();
    let coll = match a.get(1) {
        Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => return None,
    };
    Some(NamespaceTarget { db, coll })
}

const RECENT_LIMIT: usize = 5;
const RECENT_COLL_PREFIX: &str = "recent:c:";

/// Decodes a "recent collection" id (`recent:c:<connId>/<db>/<coll>`); db names never contain "/",
/// collection names may contain "/" and ":".
pub fn parse_recent_collection_id(id: &str) -> Option<(String, String)> {
    let rest = id.strip_prefix(RECENT_COLL_PREFIX)?;
    let (_, after_conn) = rest.split_once('/')?;
    let (db, coll) = after_conn.split_once('/')?;
    (!db.is_empty() && !coll.is_empty()).then(|| (db.to_string(), coll.to_string()))
}

/// A query-history entry, as far as the palette needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentQuery {
    pub id: String,
    pub db: String,
    pub script: String,
    pub session_label: String,
}

/// A recently opened collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentCollection {
    pub conn_id: Option<i64>,
    pub db: String,
    pub coll: String,
}

/// "Recent" rows: the last few distinct queries, then the last few opened collections.
pub fn recent_palette_items(queries: &[RecentQuery], colls: &[RecentCollection]) -> Vec<PaletteItem> {
    let mut out = Vec::new();
    let mut seen_q = std::collections::HashSet::new();
    for e in queries {
        if out.len() >= RECENT_LIMIT {
            break;
        }
        if !seen_q.insert((e.db.as_str(), e.script.as_str())) {
            continue;
        }
        let first = e.script.split('\n').map(|l| trim(l.strip_suffix('\r').unwrap_or(l))).find(|l| !l.is_empty()).unwrap_or("");
        out.push(PaletteItem {
            id: format!("recent:q:{}", e.id),
            group: "recent".into(),
            label: clip_utf16(first, 80).to_string(),
            detail: Some(format!("{} · {}", e.session_label, e.db)),
            keywords: Some(clip_utf16(trim(&e.script), 500).to_string()),
            ..PaletteItem::default()
        });
    }
    let mut seen_c = std::collections::HashSet::new();
    let mut n = 0;
    for c in colls {
        if n >= RECENT_LIMIT {
            break;
        }
        let conn = c.conn_id.map(|i| i.to_string()).unwrap_or_default();
        let id = format!("{RECENT_COLL_PREFIX}{conn}/{}/{}", c.db, c.coll);
        if !seen_c.insert(id.clone()) {
            continue;
        }
        n += 1;
        out.push(PaletteItem { id, group: "recent".into(), label: format!("{}.{}", c.db, c.coll), ..PaletteItem::default() });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, label: &str) -> PaletteItem {
        PaletteItem { id: id.into(), group: "G".into(), label: label.into(), ..PaletteItem::default() }
    }
    fn ids(ms: &[PaletteMatch]) -> Vec<&str> {
        ms.iter().map(|m| m.item.id.as_str()).collect()
    }

    #[test]
    fn fold_strips_vietnamese_diacritics() {
        assert_eq!(fold("Chạy truy vấn"), "chay truy van");
        assert_eq!(fold("Đóng"), "dong");
        assert_eq!(fold("Chạy truy vấn").chars().count(), "Chạy truy vấn".chars().count());
    }

    #[test]
    fn empty_query_matches_with_zero() {
        assert_eq!(match_text("orders", "  "), Some(TextMatch { score: 0, ranges: vec![] }));
    }

    #[test]
    fn substring_range() {
        assert_eq!(match_text("shop / orders", "ord").unwrap().ranges, [(7, 10)]);
    }

    #[test]
    fn prefers_word_start_occurrence() {
        assert_eq!(match_text("bordx rdx", "rdx").unwrap().ranges, [(6, 9)]);
    }

    #[test]
    fn prefix_beats_mid_word() {
        assert!(match_text("orders", "ord").unwrap().score > match_text("records", "ord").unwrap().score);
    }

    #[test]
    fn subsequence_merges_and_scores_lower() {
        let sub = match_text("new document", "nwd").unwrap();
        assert_eq!(sub.ranges, [(0, 1), (2, 3), (4, 5)]);
        assert!(sub.score < match_text("new document", "new").unwrap().score);
    }

    #[test]
    fn missing_or_out_of_order_is_none() {
        assert_eq!(match_text("orders", "xyz"), None);
        assert_eq!(match_text("abc", "cba"), None);
    }

    #[test]
    fn matches_across_diacritics() {
        assert_eq!(match_text("Chạy truy vấn", "chay").unwrap().ranges, [(0, 4)]);
    }

    fn items() -> Vec<PaletteItem> {
        vec![
            item("a", "Refresh"),
            PaletteItem { detail: Some("shop.orders".into()), ..item("b", "Export") },
            PaletteItem { group: "Collections".into(), ..item("c", "orders") },
            PaletteItem { disabled: true, ..item("d", "Disabled orders") },
            PaletteItem { keywords: Some("execute".into()), ..item("e", "Run query") },
        ]
    }

    #[test]
    fn empty_query_keeps_order_drops_disabled() {
        assert_eq!(ids(&filter_palette(&items(), "", PALETTE_LIMIT)), ["a", "b", "c", "e"]);
    }

    #[test]
    fn label_matches_outrank_detail_matches() {
        let r = filter_palette(&items(), "orders", PALETTE_LIMIT);
        assert_eq!(ids(&r), ["c", "b"]);
        assert!(r[1].ranges.is_empty());
    }

    #[test]
    fn keywords_surface_items() {
        assert_eq!(ids(&filter_palette(&items(), "exec", PALETTE_LIMIT)), ["e"]);
    }

    #[test]
    fn respects_limit() {
        assert_eq!(filter_palette(&items(), "", 2).len(), 2);
    }

    #[test]
    fn groups_by_best_match() {
        let m = |id: &str, g: &str, score| PaletteMatch { item: PaletteItem { group: g.into(), ..item(id, "x") }, score, ranges: vec![] };
        let r = group_matches(vec![m("1", "B", 9), m("2", "A", 8), m("3", "B", 7)]);
        let got: Vec<(String, Vec<String>)> =
            r.iter().map(|g| (g.group.clone(), g.matches.iter().map(|m| m.item.id.clone()).collect())).collect();
        assert_eq!(got, [("B".to_string(), vec!["1".to_string(), "3".to_string()]), ("A".to_string(), vec!["2".to_string()])]);
    }

    #[test]
    fn splits_by_ranges() {
        let p = |t: &str, h| (t.to_string(), h);
        assert_eq!(split_by_ranges("shop/orders", &[(0, 1), (5, 8)]), [p("s", true), p("hop/", false), p("ord", true), p("ers", false)]);
        assert_eq!(split_by_ranges("abc", &[]), [p("abc", false)]);
    }

    fn ns_items() -> Vec<PaletteItem> {
        namespace_palette_items(
            &[("shop".into(), vec!["orders".into(), "a.b".into()]), ("empty".into(), vec![])],
            "DBs",
            "Colls",
        )
    }

    #[test]
    fn namespace_items_collections_first() {
        let got: Vec<(String, String, Option<String>)> = ns_items().into_iter().map(|i| (i.group, i.label, i.detail)).collect();
        let row = |g: &str, l: &str, d: Option<&str>| (g.to_string(), l.to_string(), d.map(String::from));
        assert_eq!(got, [row("Colls", "orders", Some("shop")), row("Colls", "a.b", Some("shop")), row("DBs", "shop", None), row("DBs", "empty", None)]);
    }

    #[test]
    fn namespace_ids_round_trip() {
        let it = ns_items();
        assert_eq!(parse_namespace_id(&it[1].id), Some(NamespaceTarget { db: "shop".into(), coll: Some("a.b".into()) }));
        assert_eq!(parse_namespace_id(&it[3].id), Some(NamespaceTarget { db: "empty".into(), coll: None }));
    }

    #[test]
    fn matches_full_dotted_namespace() {
        assert_eq!(filter_palette(&ns_items(), "shop.ord", PALETTE_LIMIT)[0].item.label, "orders");
    }

    #[test]
    fn rejects_foreign_ids() {
        assert_eq!(parse_namespace_id("query.run"), None);
        assert_eq!(parse_namespace_id("ns:{bad"), None);
        assert_eq!(parse_namespace_id("ns:[1,2]"), None);
    }

    fn he(id: &str, script: &str) -> RecentQuery {
        RecentQuery { id: id.into(), db: "shop".into(), script: script.into(), session_label: "local".into() }
    }
    fn rc(conn: Option<i64>, db: &str, coll: &str) -> RecentCollection {
        RecentCollection { conn_id: conn, db: db.into(), coll: coll.into() }
    }

    #[test]
    fn recent_first_five_queries_then_collections() {
        let mut q = vec![he("a", "db.a.find()"), he("b", "db.a.find()")];
        q.extend(["c", "d", "e", "f", "g"].map(|s| he(s, &format!("db.{s}.find()"))));
        let colls: Vec<_> = (0..7).map(|i| rc(Some(1), "d", &format!("c{i}"))).collect();
        let out = recent_palette_items(&q, &colls);
        let mut want: Vec<String> = ["a", "c", "d", "e", "f"].iter().map(|s| format!("recent:q:{s}")).collect();
        want.extend((0..5).map(|i| format!("recent:c:1/d/c{i}")));
        assert_eq!(out.iter().map(|i| i.id.clone()).collect::<Vec<_>>(), want);
        assert!(out.iter().all(|i| i.group == "recent"));
    }

    #[test]
    fn recent_label_detail_keywords() {
        let long = "x".repeat(100);
        let mut b = he("b", &"y".repeat(600));
        b.db = "crm".into();
        let out = recent_palette_items(&[he("a", &format!("\n  \n  {long}\nsecond")), b], &[]);
        assert_eq!(out[0].label, "x".repeat(80));
        assert_eq!(out[0].detail.as_deref(), Some("local · shop"));
        assert!(out[0].keywords.as_deref().unwrap().contains("second"));
        assert_eq!(out[1].keywords.as_deref().unwrap().len(), 500);
    }

    #[test]
    fn recent_collections_dedupe_null_conn() {
        let out = recent_palette_items(&[], &[rc(None, "shop", "orders"), rc(None, "shop", "orders")]);
        assert_eq!(
            out,
            vec![PaletteItem { id: "recent:c:/shop/orders".into(), group: "recent".into(), label: "shop.orders".into(), ..PaletteItem::default() }]
        );
    }

    fn recent(id: &str, label: &str) -> PaletteItem {
        PaletteItem { group: "recent".into(), ..item(&format!("recent:{id}"), label) }
    }

    #[test]
    fn recent_boost_lifts_equal_matches() {
        let r = filter_palette(&[item("n", "orders"), recent("r", "orders-x")], "ord", PALETTE_LIMIT);
        assert_eq!(r[0].item.id, "recent:r");
    }

    #[test]
    fn recent_boost_does_not_beat_better_tier() {
        const { assert!(RECENT_BOOST > 0 && RECENT_BOOST < 150) };
        assert_eq!(filter_palette(&[recent("r", "records"), item("n", "orders")], "ord", PALETTE_LIMIT)[0].item.id, "n");
        assert_eq!(filter_palette(&[recent("r", "o_r_d"), item("n", "a/orders")], "ord", PALETTE_LIMIT)[0].item.id, "n");
    }

    #[test]
    fn recent_collection_ids_round_trip() {
        let colls = [rc(Some(3), "shop", "orders"), rc(None, "app", "events:2024/q1")];
        let parsed: Vec<_> = recent_palette_items(&[], &colls).iter().map(|i| parse_recent_collection_id(&i.id)).collect();
        assert_eq!(parsed, [Some(("shop".into(), "orders".into())), Some(("app".into(), "events:2024/q1".into()))]);
    }

    #[test]
    fn recent_collection_id_rejects_others() {
        assert_eq!(parse_recent_collection_id("recent:q:7"), None);
        assert_eq!(parse_recent_collection_id("recent:c:3/onlydb"), None);
        assert_eq!(parse_recent_collection_id("file.refresh"), None);
    }
}
