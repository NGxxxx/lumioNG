//! Exact ports of the few JavaScript built-ins the legacy domain code leans on, so ported logic
//! keeps byte-for-byte the same output (URIs written by 0.6.0 must parse the same way).
//!
//! Covers string lengths in UTF-16 units, `Number(text)`, `String(number)`, `JSON.stringify` and
//! `Date` ISO formatting/parsing.
use serde_json::{Number, Value};

/// Characters `encodeURIComponent` leaves as they are (ECMA-262 "uriUnreserved" + "#"-less marks).
fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')')
}

/// JavaScript `encodeURIComponent`: every byte of the UTF-8 encoding outside the unreserved set
/// becomes `%XX` (upper-case hex). A Rust `str` holds no lone surrogates, so this cannot fail
/// (JS throws `URIError` only for those).
pub fn encode_uri_component(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if is_unreserved(b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0xF) as usize] as char);
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Error of [`decode_uri_component`]: where JavaScript would throw `URIError: URI malformed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UriMalformed;

/// JavaScript `decodeURIComponent`: `%XX` escapes (any case) are decoded, multi-byte sequences
/// must be complete, valid UTF-8 (no overlong forms, no surrogates); anything else is an error,
/// like the `URIError` JS throws. `+` is NOT a space (that is form encoding, not URI encoding).
pub fn decode_uri_component(s: &str) -> Result<String, UriMalformed> {
    let bytes = s.as_bytes();
    let escape_at = |i: usize| -> Result<u8, UriMalformed> {
        if i + 2 >= bytes.len() || bytes[i] != b'%' {
            return Err(UriMalformed);
        }
        match (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
            (Some(h), Some(l)) => Ok(h << 4 | l),
            _ => Err(UriMalformed),
        }
    };
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'%' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        let lead = escape_at(i)?;
        i += 3;
        if lead < 0x80 {
            out.push(lead);
            continue;
        }
        // Number of bytes announced by the leading byte; 10xxxxxx or 11111xxx cannot lead.
        let n = match lead.leading_ones() {
            2 => 2,
            3 => 3,
            4 => 4,
            _ => return Err(UriMalformed),
        };
        let mut seq = vec![lead];
        for _ in 1..n {
            let b = escape_at(i)?;
            if b & 0xC0 != 0x80 {
                return Err(UriMalformed);
            }
            seq.push(b);
            i += 3;
        }
        // Rejects overlong encodings, surrogates and code points above U+10FFFF, as the spec does.
        std::str::from_utf8(&seq).map_err(|_| UriMalformed)?;
        out.extend_from_slice(&seq);
    }
    // Unescaped input bytes come from a valid `str` and decoded sequences were validated.
    String::from_utf8(out).map_err(|_| UriMalformed)
}

/// `decodeURIComponent` that gives the input back unchanged when it is malformed
/// (the legacy `safeDecode`).
pub fn safe_decode(s: &str) -> String {
    decode_uri_component(s).unwrap_or_else(|_| s.to_string())
}

/// Characters JavaScript's `String.prototype.trim` removes: Unicode White_Space plus U+FEFF (BOM).
pub fn is_js_whitespace(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

/// JavaScript `String.prototype.trim`.
pub fn trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

/// JavaScript `String.prototype.trimEnd`.
pub fn trim_end(s: &str) -> &str {
    s.trim_end_matches(is_js_whitespace)
}

/// JavaScript `parseInt(s, 10)` for the integer range: leading whitespace, optional sign, then the
/// longest run of ASCII digits; `None` where JS gives `NaN`. Digits beyond `i64` saturate
/// (Assumption: JS would keep an imprecise float; every caller range-checks ports anyway).
pub fn parse_int(s: &str) -> Option<i64> {
    let t = s.trim_start_matches(is_js_whitespace);
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let end = digits.bytes().position(|b| !b.is_ascii_digit()).unwrap_or(digits.len());
    let digits = &digits[..end];
    if digits.is_empty() {
        return None;
    }
    let mut v: i64 = 0;
    for b in digits.bytes() {
        v = v.saturating_mul(10).saturating_add(i64::from(b - b'0'));
    }
    Some(if neg { -v } else { v })
}

// ---- formerly `js` ------------------------------------------------------------------

/// `s.length` in JavaScript (UTF-16 code units).
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// Longest prefix of `s` of at most `n` UTF-16 units that never splits a character
/// (JS `s.slice(0, n)` minus a trailing lone high surrogate). Cost is bounded by `n`, not `s`.
pub(crate) fn clip_utf16(s: &str, n: usize) -> &str {
    // UTF-8 bytes >= UTF-16 units for every char, so a short byte length is already within `n`.
    if s.len() <= n {
        return s;
    }
    let mut units = 0;
    for (i, c) in s.char_indices() {
        let l = c.len_utf16();
        if units + l > n {
            return &s[..i];
        }
        units += l;
    }
    s
}

/// `s.length > n` without walking the whole string.
pub(crate) fn longer_than_utf16(s: &str, n: usize) -> bool {
    s.len() > n && clip_utf16(s, n).len() < s.len()
}

/// JavaScript `Number(text)`; NaN when the text is not a number.
pub(crate) fn js_to_number(text: &str) -> f64 {
    let t = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
    if t.is_empty() {
        return 0.0;
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let radix = match t.get(..2) {
        Some("0x" | "0X") => 16,
        Some("0o" | "0O") => 8,
        Some("0b" | "0B") => 2,
        _ => 0,
    };
    if radix != 0 {
        let digits = &t[2..];
        if digits.is_empty() {
            return f64::NAN;
        }
        let mut acc = 0f64;
        for c in digits.chars() {
            match c.to_digit(radix) {
                Some(d) => acc = acc * f64::from(radix) + f64::from(d),
                None => return f64::NAN,
            }
        }
        return acc;
    }
    // Rust's parser also accepts "inf"/"nan"/"infinity"; JS does not.
    if !t.chars().all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E')) {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// JavaScript `String(n)` for a double.
pub(crate) fn js_num_str(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if n == 0.0 {
        return "0".into();
    }
    let abs = n.abs();
    if (1e-6..1e21).contains(&abs) {
        format!("{n}")
    } else {
        let s = format!("{n:e}");
        match s.split_once('e') {
            Some((m, e)) if !e.starts_with('-') => format!("{m}e+{e}"),
            _ => s,
        }
    }
}

/// JavaScript `String(n)` for a JSON number (integers keep every digit; JS would round past 2^53).
pub(crate) fn js_number_str(n: &Number) -> String {
    if let Some(i) = n.as_i64() {
        i.to_string()
    } else if let Some(u) = n.as_u64() {
        u.to_string()
    } else {
        js_num_str(n.as_f64().unwrap_or(f64::NAN))
    }
}

/// A JS number as a JSON value: integral values become JSON integers so they compare equal to
/// values parsed from text like `1` (JS has one number type; serde_json has two).
pub(crate) fn js_number_value(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        Value::from(n as i64)
    } else {
        Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

/// JavaScript `String(v)` for a JSON value.
pub(crate) fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_str(n),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| if x.is_null() { String::new() } else { js_string(x) })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// `JSON.stringify(v)`.
pub(crate) fn stringify(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// `JSON.stringify(v, null, 2)`.
pub(crate) fn stringify_pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

/// Largest |ms| a JS `Date` accepts.
const MAX_DATE_MS: f64 = 8.64e15;

/// `new Date(ms).toISOString()`; `None` where JS would throw (NaN / out of range).
pub(crate) fn iso_from_ms(ms: f64) -> Option<String> {
    if !ms.is_finite() || ms.abs() > MAX_DATE_MS {
        return None;
    }
    let ms = ms.trunc() as i64;
    let (y, mo, d, h, mi, s, milli) = civil_from_ms(ms);
    let year = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("+{y:06}")
    };
    Some(format!("{year}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{milli:03}Z"))
}

/// Calendar fields of `ms` since the epoch (UTC).
pub(crate) fn civil_from_ms(ms: i64) -> (i64, u32, u32, i64, i64, i64, i64) {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    (y, m, d, rem / 3_600_000, rem / 60_000 % 60, rem / 1000 % 60, rem % 1000)
}

/// Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Days since 1970-01-01 of a civil date (inverse of `civil_from_days`).
pub(crate) fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// `Date.parse` for ISO-8601 text: `YYYY-MM-DD[(T| )HH:mm[:ss[.fff…]]][Z|±HH:mm|±HHmm]`; `None` = NaN.
/// Assumption: a date-time without an offset is read as UTC. JS reads it as *local* time; only
/// the date-only form is UTC in JS. Values coming from the server always carry `Z`.
/// Other formats V8's legacy parser accepts (`"Jan 1 2024"`…) are not supported.
pub(crate) fn parse_iso_ms(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let num = |from: usize, len: usize| -> Option<i64> {
        let part = b.get(from..from + len)?;
        if !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(part).ok()?.parse().ok()
    };
    let y = num(0, 4)?;
    if b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') {
        return None;
    }
    let mo = u32::try_from(num(5, 2)?).ok()?;
    let d = u32::try_from(num(8, 2)?).ok()?;
    if !(1..=12).contains(&mo) || d == 0 || d > days_in_month(y, mo) {
        return None;
    }
    let mut ms = days_from_civil(y, mo, d) * 86_400_000;
    let mut i = 10;
    if i == b.len() {
        return Some(ms as f64);
    }
    if !matches!(b[i], b'T' | b't' | b' ') {
        return None;
    }
    let h = num(i + 1, 2)?;
    if b.get(i + 3) != Some(&b':') {
        return None;
    }
    let mi = num(i + 4, 2)?;
    i += 6;
    let mut sec = 0;
    let mut milli = 0;
    if b.get(i) == Some(&b':') {
        sec = num(i + 1, 2)?;
        i += 3;
        if b.get(i) == Some(&b'.') {
            i += 1;
            let start = i;
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            if i == start {
                return None;
            }
            let frac = &s[start..i.min(start + 3)];
            milli = format!("{frac:0<3}").parse::<i64>().ok()?;
        }
    }
    if h > 24 || mi > 59 || sec > 59 || (h == 24 && (mi, sec, milli) != (0, 0, 0)) {
        return None;
    }
    ms += h * 3_600_000 + mi * 60_000 + sec * 1000 + milli;
    match b.get(i) {
        None => {}
        Some(b'Z' | b'z') if i + 1 == b.len() => {}
        Some(&sign @ (b'+' | b'-')) => {
            let oh = num(i + 1, 2)?;
            let om = match (b.get(i + 3), b.len() - i) {
                (Some(b':'), 6) => num(i + 4, 2)?,
                (_, 5) => num(i + 3, 2)?,
                _ => return None,
            };
            if oh > 23 || om > 59 {
                return None;
            }
            let off = (oh * 60 + om) * 60_000;
            ms += if sign == b'+' { -off } else { off };
        }
        _ => return None,
    }
    let ms = ms as f64;
    (ms.abs() <= MAX_DATE_MS).then_some(ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_keeps_unreserved_and_escapes_reserved() {
        assert_eq!(encode_uri_component("AZaz09-_.!~*'()"), "AZaz09-_.!~*'()");
        assert_eq!(encode_uri_component("p@ss/word"), "p%40ss%2Fword");
        assert_eq!(encode_uri_component(" &=+?#:,;$%\"<>[]{}|\\^`"), "%20%26%3D%2B%3F%23%3A%2C%3B%24%25%22%3C%3E%5B%5D%7B%7D%7C%5C%5E%60");
        assert_eq!(encode_uri_component("$external"), "%24external");
    }

    #[test]
    fn encode_unicode_as_utf8_bytes() {
        assert_eq!(encode_uri_component("é"), "%C3%A9");
        assert_eq!(encode_uri_component("—"), "%E2%80%94");
        assert_eq!(encode_uri_component("🔐"), "%F0%9F%94%90");
        assert_eq!(encode_uri_component("Tiếng Việt"), "Ti%E1%BA%BFng%20Vi%E1%BB%87t");
    }

    #[test]
    fn decode_round_trips_encode() {
        for s in ["", "plain", "p@ss&word", "pä$$wörd—🔐", "a+b c", "%41 literal"] {
            assert_eq!(decode_uri_component(&encode_uri_component(s)).unwrap(), s);
        }
    }

    #[test]
    fn decode_decodes_reserved_and_lowercase_hex() {
        assert_eq!(decode_uri_component("%2f%2F%40").unwrap(), "//@");
        assert_eq!(decode_uri_component("a+b").unwrap(), "a+b");
        assert_eq!(decode_uri_component("%c3%a9").unwrap(), "é");
        // Unescaped non-ASCII passes through.
        assert_eq!(decode_uri_component("é%20x").unwrap(), "é x");
    }

    #[test]
    fn decode_rejects_malformed_escapes() {
        for bad in ["%", "%Z", "%ZZ", "%4", "abc%", "%G1", "x%2"] {
            assert_eq!(decode_uri_component(bad), Err(UriMalformed), "{bad}");
        }
    }

    #[test]
    fn decode_rejects_invalid_utf8() {
        for bad in [
            "%80",          // continuation byte as lead
            "%C3",          // truncated
            "%C3%41",       // bad continuation
            "%C3x",         // not an escape after the lead
            "%C0%AF",       // overlong
            "%ED%A0%80",    // surrogate
            "%F4%90%80%80", // above U+10FFFF
            "%FF",          // invalid lead
        ] {
            assert_eq!(decode_uri_component(bad), Err(UriMalformed), "{bad}");
        }
    }

    #[test]
    fn safe_decode_falls_back_to_input() {
        assert_eq!(safe_decode("%ZZ"), "%ZZ");
        assert_eq!(safe_decode("a%40b"), "a@b");
    }

    #[test]
    fn trim_matches_js() {
        assert_eq!(trim("\u{FEFF} \t a b \n\u{3000}"), "a b");
        assert_eq!(trim_end("  x  "), "  x");
    }

    #[test]
    fn parse_int_matches_js() {
        assert_eq!(parse_int("1080"), Some(1080));
        assert_eq!(parse_int(" 12abc"), Some(12));
        assert_eq!(parse_int("-5"), Some(-5));
        assert_eq!(parse_int("+7"), Some(7));
        assert_eq!(parse_int(""), None);
        assert_eq!(parse_int("abc"), None);
        assert_eq!(parse_int("-"), None);
        assert_eq!(parse_int("99999999999999999999999"), Some(i64::MAX));
    }

    #[test]
    fn utf16_len_counts_code_units() {
        assert_eq!(utf16_len("abc"), 3);
        assert_eq!(utf16_len("😀"), 2);
    }
}

#[cfg(test)]
#[allow(clippy::approx_constant)]
mod compat_tests {
    use super::*;

    #[test]
    fn utf16_clip_never_splits_a_pair() {
        assert_eq!(utf16_len("a😀"), 3);
        assert_eq!(clip_utf16("a😀b", 2), "a");
        assert_eq!(clip_utf16("a😀b", 3), "a😀");
        assert!(longer_than_utf16("a😀b", 3));
        assert!(!longer_than_utf16("a😀", 3));
    }

    #[test]
    fn number_parse_matches_js() {
        assert_eq!(js_to_number(""), 0.0);
        assert_eq!(js_to_number(" 5 "), 5.0);
        assert_eq!(js_to_number("1e3"), 1000.0);
        assert_eq!(js_to_number("0x10"), 16.0);
        assert!(js_to_number("abc").is_nan());
        assert!(js_to_number("inf").is_nan());
        assert!(js_to_number("1.2.3").is_nan());
        assert_eq!(js_to_number("-Infinity"), f64::NEG_INFINITY);
    }

    #[test]
    fn number_format_matches_js() {
        assert_eq!(js_num_str(1.0), "1");
        assert_eq!(js_num_str(3.14), "3.14");
        assert_eq!(js_num_str(-0.0), "0");
        assert_eq!(js_num_str(1e21), "1e+21");
        assert_eq!(js_num_str(1.5e-7), "1.5e-7");
        assert_eq!(js_num_str(1e20), "100000000000000000000");
    }

    #[test]
    fn iso_round_trip() {
        assert_eq!(iso_from_ms(0.0).as_deref(), Some("1970-01-01T00:00:00.000Z"));
        assert_eq!(iso_from_ms(1_700_000_000_123.0).as_deref(), Some("2023-11-14T22:13:20.123Z"));
        assert_eq!(iso_from_ms(-1.0).as_deref(), Some("1969-12-31T23:59:59.999Z"));
        assert_eq!(iso_from_ms(f64::NAN), None);
        assert_eq!(parse_iso_ms("2023-11-14T22:13:20.123Z"), Some(1_700_000_000_123.0));
        assert_eq!(parse_iso_ms("1970-01-01"), Some(0.0));
        assert_eq!(parse_iso_ms("1970-01-01T01:00:00+01:00"), Some(0.0));
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00.1234Z"), Some(123.0));
        assert_eq!(parse_iso_ms("2024-02-30"), None);
        assert_eq!(parse_iso_ms("2024"), None);
        assert_eq!(parse_iso_ms("2024-01-15Tjunk"), None);
    }
}
