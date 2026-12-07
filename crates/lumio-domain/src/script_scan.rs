//! Best-effort static scan of a console script for destructive calls (the hard boundary is the
//! core's read-only lock). Port of `scriptScan.ts`.

use std::sync::LazyLock;

use regex::Regex;

/// Method names that mutate or destroy data (pure inserts intentionally excluded, like Studio 3T).
const DESTRUCTIVE: &[&str] = &[
    "updateOne",
    "updateMany",
    "update",
    "replaceOne",
    "replace",
    "deleteOne",
    "deleteMany",
    "remove",
    "bulkWrite",
    "findOneAndUpdate",
    "findOneAndReplace",
    "findOneAndDelete",
    "findAndModify",
    "dropIndexes",
    "dropIndex",
    "dropDatabase",
    "drop",
];

/// Always critical regardless of arguments.
const ALWAYS_CRITICAL: &[&str] = &["dropDatabase", "drop", "dropIndex", "dropIndexes"];
/// Critical only with a literal empty filter — a whole-collection write in disguise.
const CRITICAL_WHEN_EMPTY_FILTER: &[&str] = &["deleteMany", "updateMany", "remove"];

static BLOCK_COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)/\*.*?\*/").expect("regex"));
static LINE_COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"//[^\n]*").expect("regex"));
/// Start of a literal `load("…")` call; the rest (back-reference to the quote) is matched by hand.
static LOAD_HEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?-u:\b)load\s*\(\s*(["'`])"#).expect("regex"));
static LOAD_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*\)").expect("regex"));
/// Every mention of the identifier `load`: calls, aliases, `globalThis.load`, …
static LOAD_REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:\b)load(?-u:\b)").expect("regex"));

/// Strip block then line comments so commented-out code isn't flagged.
fn strip_comments(src: &str) -> String {
    let s = BLOCK_COMMENT.replace_all(src, " ");
    LINE_COMMENT.replace_all(&s, " ").into_owned()
}

fn call_re(name: &str) -> Regex {
    Regex::new(&format!(r"\.\s*{name}\s*\(")).expect("regex")
}

/// Distinct destructive method names invoked in the script, in catalog order.
pub fn scan_destructive(script: &str) -> Vec<String> {
    let code = strip_comments(script);
    DESTRUCTIVE.iter().filter(|n| call_re(n).is_match(&code)).map(|n| n.to_string()).collect()
}

/// `.name()` or `.name({})` (literal empty first argument); a filter in a variable falls through.
fn has_empty_filter_call(code: &str, name: &str) -> bool {
    let zero = Regex::new(&format!(r"\.\s*{name}\s*\(\s*\)")).expect("regex");
    let empty = Regex::new(&format!(r"\.\s*{name}\s*\(\s*\{{\s*\}}\s*[,)]")).expect("regex");
    zero.is_match(code) || empty.is_match(code)
}

/// Distinct critical-tier method names: these always require a typed confirmation.
pub fn scan_critical(script: &str) -> Vec<String> {
    let code = strip_comments(script);
    let mut out: Vec<String> = ALWAYS_CRITICAL.iter().filter(|n| call_re(n).is_match(&code)).map(|n| n.to_string()).collect();
    for n in CRITICAL_WHEN_EMPTY_FILTER {
        if has_empty_filter_call(&code, n) && !out.iter().any(|o| o == n) {
            out.push(n.to_string());
        }
    }
    out
}

/// Literal `load(<q>name<q>)` calls: (quote, name), non-overlapping, left to right. The name may
/// not contain the quote or a backslash (JS: `(["'`])((?:(?!\1)[^\\])*)\1\s*\)`).
fn load_calls(code: &str) -> Vec<(char, &str)> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(m) = LOAD_HEAD.captures_at(code, at) {
        let whole = m.get(0).expect("group 0");
        let quote = m[1].chars().next().expect("quote");
        let body_start = whole.end();
        let rest = &code[body_start..];
        let body_len = rest.find([quote, '\\']).unwrap_or(rest.len());
        let after = &rest[body_len..];
        if after.starts_with(quote) {
            if let Some(t) = LOAD_TAIL.find(&after[1..]) {
                out.push((quote, &rest[..body_len]));
                at = body_start + body_len + 1 + t.end();
                continue;
            }
        }
        at = whole.start() + 1;
    }
    out
}

/// The script plus the source of every saved query it `load()`s (transitively, up to `max_depth`
/// levels, like the engine), and whether some `load` could not be traced to a known snippet
/// (non-literal or interpolated argument, alias, unknown name, no library) — callers must then
/// ask for confirmation (fails closed).
pub fn with_loaded_snippets(script: &str, lookup: &dyn Fn(&str) -> Option<String>, max_depth: usize) -> (String, bool) {
    let mut parts = vec![script.to_string()];
    let mut unresolved = false;
    let mut level = vec![script.to_string()];
    let mut depth = 0;
    while depth < max_depth && !level.is_empty() {
        let mut next = Vec::new();
        for src in &level {
            let code = strip_comments(src);
            let mut resolved = 0;
            for (quote, name) in load_calls(&code) {
                if quote == '`' && name.contains("${") {
                    continue;
                }
                if let Some(body) = lookup(name) {
                    resolved += 1;
                    next.push(body);
                }
            }
            if LOAD_REF.find_iter(&code).count() > resolved {
                unresolved = true;
            }
        }
        parts.extend(next.iter().cloned());
        level = next;
        depth += 1;
    }
    (parts.join("\n"), unresolved)
}

/// Default transitive depth, matching the engine.
pub const DEFAULT_LOAD_DEPTH: usize = 8;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_update_delete_replace_remove_drop_family() {
        let ops = scan_destructive(
            "db.c.updateOne({},{}); db.c.deleteMany({}); db.c.replaceOne({},{}); db.c.remove({}); db.c.drop(); db.c.dropIndex('i'); db.dropDatabase(); db.c.bulkWrite([]); db.c.findOneAndDelete({}); db.c.findAndModify({});",
        );
        for n in [
            "updateOne",
            "deleteMany",
            "replaceOne",
            "remove",
            "drop",
            "dropIndex",
            "dropDatabase",
            "bulkWrite",
            "findOneAndDelete",
            "findAndModify",
        ] {
            assert!(ops.iter().any(|o| o == n), "{n}");
        }
    }
    #[test]
    fn does_not_flag_pure_inserts_or_reads() {
        assert!(scan_destructive("db.c.insertOne({a:1}); db.c.find({}); db.c.aggregate([]); db.c.countDocuments({});").is_empty());
    }
    #[test]
    fn dedupes_repeated_ops() {
        assert_eq!(scan_destructive("db.a.deleteOne({}); db.b.deleteOne({});"), ["deleteOne"]);
    }
    #[test]
    fn ignores_matches_inside_comments() {
        assert!(scan_destructive("// db.c.drop()\n/* db.c.deleteMany({}) */ db.c.find({})").is_empty());
    }

    #[test]
    fn critical_flags_drops_regardless_of_arguments() {
        assert_eq!(scan_critical("db.dropDatabase();"), ["dropDatabase"]);
        assert_eq!(scan_critical("db.c.drop();"), ["drop"]);
        assert_eq!(scan_critical("db.c.dropIndex('a_1');"), ["dropIndex"]);
        assert_eq!(scan_critical("db.c.dropIndexes();"), ["dropIndexes"]);
    }
    #[test]
    fn critical_flags_many_writes_only_with_a_literal_empty_filter() {
        assert_eq!(scan_critical("db.c.deleteMany({});"), ["deleteMany"]);
        assert_eq!(scan_critical("db.c.deleteMany();"), ["deleteMany"]);
        assert_eq!(scan_critical("db.c.updateMany({}, {$set:{a:1}});"), ["updateMany"]);
        assert_eq!(scan_critical("db.c.remove({});"), ["remove"]);
    }
    #[test]
    fn critical_ignores_a_real_filter() {
        assert!(scan_critical("db.c.deleteMany({status:'old'});").is_empty());
        assert!(scan_critical("db.c.updateMany({a:1}, {$set:{b:2}});").is_empty());
    }
    #[test]
    fn critical_ignores_a_filter_in_a_variable() {
        assert!(scan_critical("var f = {}; db.c.deleteMany(f);").is_empty());
    }
    #[test]
    fn critical_ignores_single_doc_ops() {
        assert!(scan_critical("db.c.deleteOne({}); db.c.updateOne({}, {$set:{a:1}});").is_empty());
    }
    #[test]
    fn critical_dedupes_and_ignores_comments() {
        assert_eq!(scan_critical("db.c.drop(); db.d.drop(); // db.dropDatabase()"), ["drop"]);
    }

    fn lib(n: &str) -> Option<String> {
        match n {
            "wipe" => Some("db.logs.deleteMany({})".into()),
            "outer" => Some(r#"load("wipe")"#.into()),
            "loop" => Some(r#"load("loop")"#.into()),
            "safe" => Some("db.logs.find()".into()),
            _ => None,
        }
    }
    fn unresolved(script: &str) -> bool {
        with_loaded_snippets(script, &lib, DEFAULT_LOAD_DEPTH).1
    }

    #[test]
    fn appends_loaded_snippets_so_the_scan_sees_them() {
        let (text, unres) = with_loaded_snippets(r#"load("outer")"#, &lib, DEFAULT_LOAD_DEPTH);
        assert!(!unres);
        assert_eq!(scan_destructive(&text), ["deleteMany"]);
        assert!(scan_critical(&text).contains(&"deleteMany".to_string()));
    }
    #[test]
    fn reads_backtick_literals_without_interpolation() {
        let (text, unres) = with_loaded_snippets("load(`wipe`)", &lib, DEFAULT_LOAD_DEPTH);
        assert!(!unres);
        assert_eq!(scan_destructive(&text), ["deleteMany"]);
    }
    #[test]
    fn quiet_for_plain_scripts_safe_loads_and_commented_loads() {
        assert!(!unresolved("db.c.find()"));
        assert!(!unresolved(r#"load("safe")"#));
        assert!(!unresolved("// load(n)\n/* load(\"x\") */ db.c.find()"));
        assert!(!unresolved("db.payload.find()"));
        assert!(!unresolved(r#"globalThis.load("safe")"#));
    }
    #[test]
    fn fails_closed_on_loads_it_cannot_resolve() {
        for s in [
            r#"var n = "wipe"; load(n)"#,
            r#"load("wi" + "pe")"#,
            "load(`w${'ipe'}`)",
            r#"var l = load; l("wipe")"#,
            "globalThis.load(n)",
            r#"this["load"]("wipe")"#,
            r#"load("missing")"#,
            r#"load("wipe", 1)"#,
        ] {
            assert!(unresolved(s), "{s}");
        }
    }
    #[test]
    fn fails_closed_when_a_loaded_snippet_loads_dynamically() {
        let lk = |n: &str| (n == "dyn").then(|| "load(x)".to_string());
        assert!(with_loaded_snippets(r#"load("dyn")"#, &lk, DEFAULT_LOAD_DEPTH).1);
    }
    #[test]
    fn unresolved_when_the_library_is_unavailable() {
        assert!(with_loaded_snippets(r#"load("wipe")"#, &|_| None, DEFAULT_LOAD_DEPTH).1);
    }
    #[test]
    fn stops_at_the_depth_cap_on_cycles() {
        let (text, _) = with_loaded_snippets(r#"load("loop")"#, &lib, DEFAULT_LOAD_DEPTH);
        assert_eq!(text.lines().count(), 1 + DEFAULT_LOAD_DEPTH);
    }
}
