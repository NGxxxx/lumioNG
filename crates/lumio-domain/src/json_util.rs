//! Small helpers shared by the server/admin ports: lenient JSON object access like the TS code's
//! `(x ?? {}) as Record<…>` casts, and JS number formatting (`toFixed`, `toLocaleString("en-US")`,
//! `Math.round`). Crate-internal.
use std::sync::LazyLock;

use serde_json::{Map, Value};

pub(crate) static EMPTY: LazyLock<Map<String, Value>> = LazyLock::new(Map::new);

/// `v` as an object, or an empty one (JS `obj(v)` / `(v ?? {}) as Record`).
pub(crate) fn obj(v: Option<&Value>) -> &Map<String, Value> {
    match v {
        Some(Value::Object(o)) => o,
        _ => &EMPTY,
    }
}

/// Field `k` as a number (plain JSON or a numeric ExtJSON wrapper).
pub(crate) fn num(o: &Map<String, Value>, k: &str) -> Option<f64> {
    o.get(k).and_then(crate::extjson::num_from_ext)
}

/// `typeof v === "string" ? v : null`.
pub(crate) fn str_of(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(String::from)
}

/// `JSON.parse(text)` as an object; a non-object document reads as `{}` (field reads give
/// `undefined` in JS). `Err` where JS would throw.
pub(crate) fn parse_obj(text: &str) -> Result<Map<String, Value>, serde_json::Error> {
    Ok(match serde_json::from_str::<Value>(text)? {
        Value::Object(o) => o,
        _ => Map::new(),
    })
}

/// `try { JSON.parse } catch` returning only plain objects.
pub(crate) fn parse_obj_opt(text: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(text).ok()? {
        Value::Object(o) => Some(o),
        _ => None,
    }
}

/// JS `Math.round` (halves round toward +∞).
pub(crate) fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// JS `x.toFixed(digits)` for finite `x`: rounds the exact decimal value half away from zero
/// (`format!` rounds exact ties to even: `1.25` → "1.2", JS gives "1.3").
pub(crate) fn to_fixed(x: f64, digits: usize) -> String {
    // 80 places is the exact expansion for every |x| ≥ 2^-26, far below any value formatted here.
    let s = round_half_up(&format!("{:.80}", x.abs()), digits);
    if x < 0.0 {
        format!("-{s}")
    } else {
        s
    }
}

/// Round a non-negative decimal string to `digits` fraction digits, halves up.
fn round_half_up(dec: &str, digits: usize) -> String {
    let (int, frac) = dec.split_once('.').unwrap_or((dec, ""));
    let mut kept: Vec<u8> = int.bytes().chain(frac.bytes().chain(std::iter::repeat(b'0')).take(digits)).collect();
    if frac.as_bytes().get(digits).is_some_and(|d| *d >= b'5') {
        let mut i = kept.len();
        loop {
            if i == 0 {
                kept.insert(0, b'1');
                break;
            }
            i -= 1;
            if kept[i] == b'9' {
                kept[i] = b'0';
            } else {
                kept[i] += 1;
                break;
            }
        }
    }
    let int_len = kept.len() - digits;
    let mut s = String::from_utf8(kept[..int_len].to_vec()).unwrap_or_default();
    if digits > 0 {
        s.push('.');
        s.push_str(std::str::from_utf8(&kept[int_len..]).unwrap_or_default());
    }
    s
}

/// JS `n.toLocaleString("en-US")`: thousands separators, at most 3 fraction digits.
pub(crate) fn locale_en(n: f64) -> String {
    if !n.is_finite() {
        return crate::js::js_num_str(n).replace("Infinity", "∞");
    }
    // Intl rounds the shortest round-trip decimal (not the exact binary value) half away from zero.
    let s = round_half_up(&format!("{}", n.abs()), 3);
    let (digits, frac) = s.split_once('.').unwrap_or((&s, ""));
    let sign = if n < 0.0 { "-" } else { "" };
    let mut grouped = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() {
        format!("{sign}{grouped}")
    } else {
        format!("{sign}{grouped}.{frac}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_fixed_matches_js() {
        assert_eq!(to_fixed(1.25, 1), "1.3");
        assert_eq!(to_fixed(1.5, 1), "1.5");
        assert_eq!(to_fixed(5.0, 1), "5.0");
        assert_eq!(to_fixed(12.345, 0), "12");
        assert_eq!(to_fixed(-1.25, 1), "-1.3");
        assert_eq!(to_fixed(0.0, 1), "0.0");
        assert_eq!(to_fixed(0.15, 1), "0.1");
        assert_eq!(to_fixed(1.005, 2), "1.00");
        assert_eq!(to_fixed(-0.04, 1), "-0.0");
        assert_eq!(to_fixed(2.5, 0), "3");
        assert_eq!(to_fixed(9.96, 1), "10.0");
    }

    #[test]
    fn locale_en_groups() {
        assert_eq!(locale_en(1_234_567.0), "1,234,567");
        assert_eq!(locale_en(999.0), "999");
        assert_eq!(locale_en(-1234.5), "-1,234.5");
        assert_eq!(locale_en(0.1234), "0.123");
        assert_eq!(locale_en(0.1235), "0.124");
    }

    #[test]
    fn js_round_halves_up() {
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(js_round(84.6), 85.0);
    }
}
