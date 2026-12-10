//! Compact page store: the documents of one result page, shared by the Table, Tree and JSON views.
//!
//! # Why
//! A parsed `serde_json` document costs ~640 bytes per Canonical ExtJSON field (every
//! `{"$numberInt": "5"}` is a map with a heap key and a heap string): 25,000 × 40 fields ≈ 640 MiB.
//! The views only ever look at the rows on screen, so the store keeps every document as its
//! **Canonical ExtJSON text in one arena** (≈ 40 bytes per field) and parses a document only when a
//! view asks for it. Parsed documents live in a small bounded cache ([`CACHE_DOCS`] documents,
//! [`CACHE_BYTES`] of source text), so re-reading the visible rows (horizontal scroll, selection
//! changes) does not re-parse them.
//!
//! # Input
//! [`DocStore::from_raw`] takes any iterator of `AsRef<str>`, one Canonical ExtJSON object per item.
//! `lumio-grid` does not depend on `lumio-core`; the host converts its page
//! (`Vec<lumio_core::bson_json::RawDoc>` = `Vec<Box<serde_json::value::RawValue>>`) with
//! `DocStore::from_raw(page.iter().map(|d| d.get()))` and then drops the page. The text is copied
//! once into the arena (the page's own allocations can be freed right after).
//!
//! [`DocStore::from_docs`] wraps already parsed documents (`Rc<Vec<Doc>>`) without copying, for
//! callers that have them anyway (tests, small script results).
//!
//! A text that is not a JSON object reads as an empty document (the core always sends objects).
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::rc::Rc;

use lumio_domain::doc::Doc;
use lumio_domain::docid::id_json;
use lumio_domain::schema::flatten_paths;

/// Parsed documents kept per store (≥ the rows a view shows at once, with headroom).
pub const CACHE_DOCS: usize = 256;
/// Source-text budget of the cache: big documents evict earlier (parsed ≈ 10–20 × the text).
pub const CACHE_BYTES: usize = 4 << 20;
/// Entries kept even over the byte budget (the visible rows must not thrash).
const CACHE_MIN_DOCS: usize = 48;

/// A document handed out by the store: borrowed from parsed input, or shared from the cache.
#[derive(Debug, Clone)]
pub enum DocRef<'a> {
    Borrowed(&'a Doc),
    Shared(Rc<Doc>),
}

impl Deref for DocRef<'_> {
    type Target = Doc;
    fn deref(&self) -> &Doc {
        match self {
            DocRef::Borrowed(d) => d,
            DocRef::Shared(d) => d,
        }
    }
}

enum Backing {
    Parsed(Rc<Vec<Doc>>),
    /// All texts concatenated; document `i` is `text[ends[i - 1]..ends[i]]` (`0` for `i = 0`).
    Raw { text: Box<str>, ends: Box<[usize]> },
}

#[derive(Default)]
struct Cache {
    map: HashMap<usize, (Rc<Doc>, usize, u64)>,
    bytes: usize,
    clock: u64,
}

impl Cache {
    fn get(&mut self, i: usize) -> Option<Rc<Doc>> {
        self.clock += 1;
        let clock = self.clock;
        self.map.get_mut(&i).map(|e| {
            e.2 = clock;
            e.0.clone()
        })
    }

    fn insert(&mut self, i: usize, doc: Rc<Doc>, bytes: usize) {
        self.clock += 1;
        self.bytes += bytes;
        self.map.insert(i, (doc, bytes, self.clock));
        while self.map.len() > CACHE_DOCS || (self.bytes > CACHE_BYTES && self.map.len() > CACHE_MIN_DOCS) {
            // Least recently used; a linear scan over ≤ 256 entries, only on a miss.
            let Some((&old, _)) = self.map.iter().min_by_key(|(_, e)| e.2) else { break };
            if let Some((_, b, _)) = self.map.remove(&old) {
                self.bytes -= b;
            }
        }
    }
}

/// The documents of one page. Cheap to share: hand one `Rc<DocStore>` to every view.
pub struct DocStore {
    backing: Backing,
    cache: RefCell<Cache>,
}

impl Default for DocStore {
    fn default() -> Self {
        DocStore::from_docs(Rc::new(Vec::new()))
    }
}

impl std::fmt::Debug for DocStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DocStore").field("len", &self.len()).field("raw", &self.is_raw()).finish()
    }
}

impl DocStore {
    /// Already parsed documents (no copy, no cache).
    pub fn from_docs(docs: Rc<Vec<Doc>>) -> Self {
        DocStore { backing: Backing::Parsed(docs), cache: RefCell::default() }
    }

    /// Canonical ExtJSON texts, one object per item (see the module doc).
    pub fn from_raw<I, S>(docs: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let iter = docs.into_iter();
        let mut text = String::new();
        let mut ends = Vec::with_capacity(iter.size_hint().0);
        for d in iter {
            text.push_str(d.as_ref());
            ends.push(text.len());
        }
        DocStore {
            backing: Backing::Raw { text: text.into_boxed_str(), ends: ends.into_boxed_slice() },
            cache: RefCell::default(),
        }
    }

    pub fn len(&self) -> usize {
        match &self.backing {
            Backing::Parsed(d) => d.len(),
            Backing::Raw { ends, .. } => ends.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether the documents are kept as text (parsed on demand).
    pub fn is_raw(&self) -> bool {
        matches!(self.backing, Backing::Raw { .. })
    }

    /// Source text of document `i` (raw stores only).
    pub fn raw(&self, i: usize) -> Option<&str> {
        match &self.backing {
            Backing::Parsed(_) => None,
            Backing::Raw { text, ends } => {
                let end = *ends.get(i)?;
                let start = if i == 0 { 0 } else { ends[i - 1] };
                Some(&text[start..end])
            }
        }
    }

    /// Heap bytes held by the store itself (arena + offsets; the parsed input of
    /// [`DocStore::from_docs`] is not counted, the cache is not counted).
    pub fn heap_bytes(&self) -> usize {
        match &self.backing {
            Backing::Parsed(_) => 0,
            Backing::Raw { text, ends } => text.len() + ends.len() * std::mem::size_of::<usize>(),
        }
    }

    /// Document `i`, through the cache (for rows a view displays).
    pub fn get(&self, i: usize) -> Option<DocRef<'_>> {
        match &self.backing {
            Backing::Parsed(d) => d.get(i).map(DocRef::Borrowed),
            Backing::Raw { .. } => {
                if let Some(d) = self.cache.borrow_mut().get(i) {
                    return Some(DocRef::Shared(d));
                }
                let raw = self.raw(i)?;
                let doc = Rc::new(parse_doc(raw));
                self.cache.borrow_mut().insert(i, doc.clone(), raw.len());
                Some(DocRef::Shared(doc))
            }
        }
    }

    /// Document `i` without filling the cache (bulk work: copy of many rows, expand all, samples).
    pub fn load(&self, i: usize) -> Option<DocRef<'_>> {
        match &self.backing {
            Backing::Parsed(d) => d.get(i).map(DocRef::Borrowed),
            Backing::Raw { .. } => {
                if let Some(d) = self.cache.borrow_mut().get(i) {
                    return Some(DocRef::Shared(d));
                }
                self.raw(i).map(|r| DocRef::Shared(Rc::new(parse_doc(r))))
            }
        }
    }

    /// The first document whose `_id` (canonical ExtJSON, `lumio_domain::docid::id_json`) is
    /// `id_text`; documents are parsed one at a time, never the whole page at once.
    pub fn find_by_id(&self, id_text: &str) -> Option<Doc> {
        (0..self.len()).find_map(|i| self.load(i).filter(|d| id_json(d).as_deref() == Some(id_text)).map(|d| (*d).clone()))
    }

    /// Run `f` on the first `n` documents as one slice (parsed temporarily for a raw store).
    pub fn with_head<R>(&self, n: usize, f: impl FnOnce(&[Doc]) -> R) -> R {
        match &self.backing {
            Backing::Parsed(d) => f(&d[..d.len().min(n)]),
            Backing::Raw { .. } => {
                let head: Vec<Doc> = (0..self.len().min(n)).filter_map(|i| self.raw(i)).map(parse_doc).collect();
                f(&head)
            }
        }
    }

    /// All leaf dot-paths across every document, in discovery order, `_id` first — exactly
    /// `lumio_domain::schema::flatten_paths`, but for a raw store computed by scanning the text
    /// (nothing is parsed into values).
    pub fn leaf_paths(&self) -> Vec<String> {
        match &self.backing {
            Backing::Parsed(d) => flatten_paths(d),
            Backing::Raw { .. } => {
                let mut c = PathCollector::default();
                for i in 0..self.len() {
                    if let Some(r) = self.raw(i) {
                        c.scan(r);
                    }
                }
                c.finish()
            }
        }
    }

    /// Number of parsed documents currently cached (tests/diagnostics).
    pub fn cached(&self) -> usize {
        self.cache.borrow().map.len()
    }
}

fn parse_doc(raw: &str) -> Doc {
    serde_json::from_str(raw).unwrap_or_default()
}

// ── leaf-path scanner ───────────────────────────────────────────────────────────────────────────

/// Same set as `lumio_domain::extjson`'s wrapper keys: an object holding any of them is a value,
/// not a container.
const WRAPPER_KEYS: [&str; 15] = [
    "$oid",
    "$date",
    "$numberInt",
    "$numberLong",
    "$numberDouble",
    "$numberDecimal",
    "$binary",
    "$regularExpression",
    "$timestamp",
    "$minKey",
    "$maxKey",
    "$code",
    "$symbol",
    "$dbPointer",
    "$undefined",
];

/// Collects leaf paths across documents like `flatten_paths`: depth-first, first-seen order,
/// recursing only into non-empty plain objects (arrays, ExtJSON wrappers, `{}` are leaves).
#[derive(Default)]
struct PathCollector {
    seen: HashSet<String>,
    order: Vec<String>,
    /// Leaf paths of the current document, not yet merged (a later wrapper key can retract them).
    pend: String,
    pend_ranges: Vec<(usize, usize)>,
    path: String,
}

struct Scan<'a> {
    b: &'a [u8],
    s: &'a str,
    i: usize,
}

impl<'a> Scan<'a> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\n' | b'\r' | b'\t') {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> Option<()> {
        self.ws();
        (self.peek()? == c).then(|| self.i += 1)
    }

    /// A string at the cursor; returns its raw content (without quotes) and whether it has escapes.
    fn string(&mut self) -> Option<(&'a str, bool)> {
        self.eat(b'"')?;
        let start = self.i;
        let mut esc = false;
        loop {
            match *self.b.get(self.i)? {
                b'"' => break,
                b'\\' => {
                    esc = true;
                    self.i += 2;
                }
                _ => self.i += 1,
            }
        }
        let raw = self.s.get(start..self.i)?;
        self.i += 1;
        Some((raw, esc))
    }

    /// Skip one value of any kind.
    fn skip_value(&mut self) -> Option<()> {
        self.ws();
        match self.peek()? {
            b'"' => self.string().map(|_| ()),
            b'{' | b'[' => {
                let mut depth = 0usize;
                loop {
                    match *self.b.get(self.i)? {
                        b'"' => {
                            self.string()?;
                            continue;
                        }
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth -= 1;
                            if depth == 0 {
                                self.i += 1;
                                return Some(());
                            }
                        }
                        _ => {}
                    }
                    self.i += 1;
                }
            }
            _ => {
                let start = self.i;
                while self.i < self.b.len() && !matches!(self.b[self.i], b',' | b'}' | b']' | b' ' | b'\n' | b'\r' | b'\t') {
                    self.i += 1;
                }
                (self.i > start).then_some(())
            }
        }
    }
}

impl PathCollector {
    fn scan(&mut self, raw: &str) {
        self.pend.clear();
        self.pend_ranges.clear();
        self.path.clear();
        let mut s = Scan { b: raw.as_bytes(), s: raw, i: 0 };
        if self.object(&mut s, true).is_none() {
            // Malformed text: such a document parses as empty, so it contributes no paths.
            return;
        }
        for &(a, b) in &self.pend_ranges {
            let p = &self.pend[a..b];
            if !self.seen.contains(p) {
                self.seen.insert(p.to_string());
                self.order.push(p.to_string());
            }
        }
    }

    fn push_leaf(&mut self) {
        let a = self.pend.len();
        self.pend.push_str(&self.path);
        self.pend_ranges.push((a, self.pend.len()));
    }

    /// An object at the cursor; `self.path` is its path. A nested object that turns out to be a
    /// leaf (empty or ExtJSON wrapper) is recorded as one path; the document itself always recurses.
    fn object(&mut self, s: &mut Scan<'_>, top: bool) -> Option<()> {
        s.eat(b'{')?;
        let mark = (self.pend.len(), self.pend_ranges.len());
        let base = self.path.len();
        let mut leaf = !top; // stays true for `{}`
        let mut wrapper = false;
        s.ws();
        if s.peek()? == b'}' {
            s.i += 1;
        } else {
            loop {
                let (key, esc) = s.string()?;
                s.eat(b':')?;
                s.ws();
                if !top && !wrapper && WRAPPER_KEYS.contains(&key) {
                    wrapper = true;
                }
                if wrapper {
                    s.skip_value()?;
                } else {
                    leaf = false;
                    if !self.path.is_empty() {
                        self.path.push('.');
                    }
                    if esc {
                        let k: String = serde_json::from_str(&format!("\"{key}\"")).ok()?;
                        self.path.push_str(&k);
                    } else {
                        self.path.push_str(key);
                    }
                    if s.peek()? == b'{' {
                        self.object(s, false)?;
                    } else {
                        s.skip_value()?;
                        self.push_leaf();
                    }
                    self.path.truncate(base);
                }
                s.ws();
                match s.peek()? {
                    b',' => s.i += 1,
                    b'}' => {
                        s.i += 1;
                        break;
                    }
                    _ => return None,
                }
                s.ws();
            }
        }
        if leaf || wrapper {
            self.pend.truncate(mark.0);
            self.pend_ranges.truncate(mark.1);
            self.push_leaf();
        }
        Some(())
    }

    fn finish(self) -> Vec<String> {
        let mut order = self.order;
        if let Some(i) = order.iter().position(|p| p == "_id") {
            let id = order.remove(i);
            order.insert(0, id);
        }
        order
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn obj(v: Value) -> Doc {
        v.as_object().unwrap().clone()
    }

    fn both(texts: &[&str]) -> (Vec<String>, Vec<String>) {
        let parsed: Vec<Doc> = texts.iter().map(|t| serde_json::from_str(t).unwrap()).collect();
        (DocStore::from_raw(texts.iter()).leaf_paths(), flatten_paths(&parsed))
    }

    #[test]
    fn find_by_id_parses_one_at_a_time_and_skips_the_cache() {
        let s = DocStore::from_raw(["{\"_id\":1,\"a\":1}", "{\"_id\":{\"$oid\":\"64b000000000000000000001\"},\"a\":2}"]);
        assert_eq!(s.find_by_id("{\"$oid\":\"64b000000000000000000001\"}").map(|d| d["a"].clone()), Some(json!(2)));
        assert_eq!(s.find_by_id("1").map(|d| d["a"].clone()), Some(json!(1)));
        assert_eq!(s.find_by_id("3"), None);
        assert_eq!(s.cached(), 0);
    }

    #[test]
    fn raw_get_parses_and_caches() {
        let s = DocStore::from_raw(["{\"a\":1}", "{\"b\":{\"$numberInt\":\"2\"}}"]);
        assert_eq!(s.len(), 2);
        assert!(s.is_raw());
        assert_eq!(s.raw(1), Some("{\"b\":{\"$numberInt\":\"2\"}}"));
        assert_eq!(*s.get(0).unwrap(), obj(json!({"a": 1})));
        assert_eq!(s.cached(), 1);
        assert_eq!(*s.load(1).unwrap(), obj(json!({"b": {"$numberInt": "2"}})));
        assert_eq!(s.cached(), 1, "load does not fill the cache");
        assert!(s.get(2).is_none());
        assert_eq!(s.heap_bytes(), 31 + 2 * std::mem::size_of::<usize>());
    }

    #[test]
    fn malformed_text_is_an_empty_document() {
        let s = DocStore::from_raw(["not json", "[1]", "{\"a\":"]);
        assert!(s.get(0).unwrap().is_empty());
        assert!(s.get(1).unwrap().is_empty());
        assert!(s.leaf_paths().is_empty());
    }

    #[test]
    fn cache_is_bounded() {
        let texts: Vec<String> = (0..CACHE_DOCS + 50).map(|i| format!("{{\"i\":{i}}}")).collect();
        let s = DocStore::from_raw(&texts);
        for i in 0..texts.len() {
            s.get(i);
        }
        assert_eq!(s.cached(), CACHE_DOCS);
        // The most recent ones stay.
        assert!(s.cache.borrow().map.contains_key(&(texts.len() - 1)));
        assert!(!s.cache.borrow().map.contains_key(&0));
        // Big documents: the byte budget wins, down to the minimum entry count.
        let big: Vec<String> = (0..100).map(|i| format!("{{\"i\":{i},\"s\":\"{}\"}}", "x".repeat(CACHE_BYTES / 40))).collect();
        let s = DocStore::from_raw(&big);
        for i in 0..big.len() {
            s.get(i);
        }
        assert_eq!(s.cached(), CACHE_MIN_DOCS);
    }

    #[test]
    fn parsed_backing_borrows() {
        let docs = Rc::new(vec![obj(json!({"x": {"y": 1}}))]);
        let s = DocStore::from_docs(docs.clone());
        assert!(matches!(s.get(0), Some(DocRef::Borrowed(_))));
        assert_eq!(s.leaf_paths(), vec!["x.y"]);
        assert_eq!(s.with_head(5, |d| d.len()), 1);
        assert_eq!(s.heap_bytes(), 0);
    }

    #[test]
    fn leaf_paths_match_flatten_paths() {
        let cases = [
            r#"{"a":1,"_id":{"$oid":"aa"},"n":{"x":{"y":true},"z":[{"q":1}]}}"#,
            r#"{"w":{"k":1,"$oid":"late wrapper"},"e":{},"d":{"$date":{"$numberLong":"1"}}}"#,
            r#"{"k\"q":{"é":1,"a.b":null},"":{"x":1},"$oid":"top-level wrapper key is a field"}"#,
            r#"{ "sp" : { "a" : [ 1 , { "b" : "}" } ] , "c" : "x\\" } , "n" : -1.5e3 }"#,
            r#"{"n":{"x":1},"m":"s"}"#,
            r#"{"bin":{"$binary":{"base64":"AA==","subType":"00"}},"r":{"$regularExpression":{"pattern":"{","options":""}}}"#,
            r#"{"deep":{"a":{"b":{"c":{"d":[]}}}},"str":"with \"quotes\" and {braces}"}"#,
        ];
        let (raw, parsed) = both(&cases);
        assert_eq!(raw, parsed);
        assert!(raw.contains(&"k\"q.é".to_string()) && raw.contains(&"w".to_string()), "{raw:?}");
        assert_eq!(raw[0], "_id");
    }

    #[test]
    fn leaf_paths_match_on_pretty_printed_input() {
        let d = json!({"_id": 1, "a": {"b": {"$numberInt": "1"}, "c": [1, {"x": 2}]}, "e": {}});
        let pretty = serde_json::to_string_pretty(&d).unwrap();
        let (raw, parsed) = both(&[&pretty]);
        assert_eq!(raw, parsed);
    }
}
