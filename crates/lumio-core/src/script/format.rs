//! Query tab "Format" (0.6.0 `CodeEditor.format`): pretty-prints a script with js-beautify 2.0.3,
//! the library 0.6.0 used, with the same options (`indent_size: 2`, `space_in_empty_paren: false`,
//! `brace_style: "collapse"`). The unmodified upstream build (`vendor/js_beautify.js`, MIT, licence in
//! its header) runs in a fresh QuickJS runtime per call: no Rust JS formatter matches its output.

use rquickjs::{CatchResultExt, Context, Runtime};

const JS_BEAUTIFY: &str = include_str!("vendor/js_beautify.js");

/// Upper bound for one format call (a pathological input must not hang the worker thread).
const TIMEOUT_MS: u128 = 10_000;

/// `source` pretty-printed as 0.6.0's Format did. Blocking (QuickJS); call off the UI thread.
pub fn beautify(source: &str) -> Result<String, String> {
    let rt = Runtime::new().map_err(|e| e.to_string())?;
    rt.set_memory_limit(128 * 1024 * 1024);
    let start = std::time::Instant::now();
    rt.set_interrupt_handler(Some(Box::new(move || start.elapsed().as_millis() > TIMEOUT_MS)));
    let ctx = Context::full(&rt).map_err(|e| e.to_string())?;
    ctx.with(|ctx| {
        ctx.globals().set("__SRC", source).map_err(|e| e.to_string())?;
        // The UMD footer exports through `exports` when it exists.
        let src = format!(
            "var exports = {{}};\n{JS_BEAUTIFY}\n;exports.js_beautify(__SRC, {{ indent_size: 2, space_in_empty_paren: false, brace_style: \"collapse\" }})"
        );
        match ctx.eval::<rquickjs::String, _>(src).catch(&ctx) {
            Ok(s) => s.to_string().map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::beautify;

    /// `(input, output)` produced by js-beautify 2.0.3 under Node with the options above.
    const CASES: [(&str, &str); 10] = [
        ("db.users.find({a:1,b:{$gt:2}}).sort({b:-1}).limit(5)", "db.users.find({\n  a: 1,\n  b: {\n    $gt: 2\n  }\n}).sort({\n  b: -1\n}).limit(5)"),
        (
            "db.orders.aggregate([{$match:{status:\"A\"}},{$group:{_id:\"$cust\",total:{$sum:\"$amount\"}}}])",
            "db.orders.aggregate([{\n  $match: {\n    status: \"A\"\n  }\n}, {\n  $group: {\n    _id: \"$cust\",\n    total: {\n      $sum: \"$amount\"\n    }\n  }\n}])",
        ),
        (
            "const x = db.c.findOne();\nif(x){print(x._id)}else{print(\"none\")}",
            "const x = db.c.findOne();\nif (x) {\n  print(x._id)\n} else {\n  print(\"none\")\n}",
        ),
        ("db.c.find({}, {name:1})", "db.c.find({}, {\n  name: 1\n})"),
        ("db.c.find()   ;  db.d.find()", "db.c.find();\ndb.d.find()"),
        (
            "// note\ndb.c.find({tags:[1,2,3], re:/ab+c/i, s:`t ${1}`})",
            "// note\ndb.c.find({\n  tags: [1, 2, 3],\n  re: /ab+c/i,\n  s: `t ${1}`\n})",
        ),
        ("already\n  formatted", "already\nformatted"),
        ("db.c.find({name:\"tiếng Việt\"})", "db.c.find({\n  name: \"tiếng Việt\"\n})"),
        ("db.c.find({a:1", "db.c.find({\n      a: 1"),
        ("", ""),
    ];

    #[test]
    fn formats_like_0_6_0_js_beautify() {
        for (input, expected) in CASES {
            assert_eq!(beautify(input).unwrap(), expected, "input: {input:?}");
        }
    }

    #[test]
    fn formatting_is_idempotent_on_its_output() {
        let once = beautify(CASES[1].0).unwrap();
        assert_eq!(beautify(&once).unwrap(), once);
    }
}
