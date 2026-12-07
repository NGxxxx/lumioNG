//! Validate and build ExtJSON values for BSON numeric types (shared by inline edit and tree).
//! Port of `bsonnum.ts`.
use serde_json::{json, Value};

use crate::js_compat::{js_number_value, js_to_number};

/// New value, or a message key (`err_number_int32`…) on invalid input. (`RebuildResult` in `celledit.ts`.)
pub type RebuildResult = Result<Value, &'static str>;

/// BSON numeric kinds that share validation rules across inline edit and the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumericKind {
    Int,
    Long,
    Double,
    Decimal,
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `/^-?\d+$/`
fn is_int_text(t: &str) -> bool {
    digits(t.strip_prefix('-').unwrap_or(t))
}

/// `/^-?\d+(\.\d+)?$/`
fn is_decimal_text(t: &str) -> bool {
    let d = t.strip_prefix('-').unwrap_or(t);
    match d.split_once('.') {
        None => digits(d),
        Some((a, b)) => digits(a) && digits(b),
    }
}

/// Build an ExtJSON value of `kind` from raw text. `prefer_bare` (double only) keeps a bare JSON
/// number instead of `{ $numberDouble }` — used by the pipeline builder, never by grid editing.
pub fn rebuild_number(kind: NumericKind, t: &str, prefer_bare: bool) -> RebuildResult {
    match kind {
        NumericKind::Int => {
            let n = js_to_number(t);
            if !n.is_finite() || n.fract() != 0.0 || !(-2_147_483_648.0..=2_147_483_647.0).contains(&n) {
                return Err("err_number_int32");
            }
            Ok(json!({ "$numberInt": (n as i64).to_string() }))
        }
        NumericKind::Long => {
            if !is_int_text(t) {
                return Err("err_number_integer");
            }
            // Too many digits for i128 is certainly out of the i64 range too.
            match t.parse::<i128>() {
                Ok(v) if i64::try_from(v).is_ok() => Ok(json!({ "$numberLong": t })),
                _ => Err("err_number_int64_overflow"),
            }
        }
        NumericKind::Double => {
            let n = js_to_number(t);
            if t.is_empty() || !n.is_finite() {
                return Err("err_number_invalid");
            }
            if prefer_bare {
                return Ok(js_number_value(n));
            }
            Ok(json!({ "$numberDouble": t }))
        }
        NumericKind::Decimal => {
            if !is_decimal_text(t) {
                return Err("err_number_decimal_invalid");
            }
            Ok(json!({ "$numberDecimal": t }))
        }
    }
}

#[cfg(test)]
#[allow(clippy::approx_constant)]
mod tests {
    use super::*;
    use NumericKind::*;

    #[test]
    fn valid_int() {
        assert_eq!(rebuild_number(Int, "5", false), Ok(json!({"$numberInt": "5"})));
        assert_eq!(rebuild_number(Int, "-2147483648", false), Ok(json!({"$numberInt": "-2147483648"})));
        assert_eq!(rebuild_number(Int, "2147483647", false), Ok(json!({"$numberInt": "2147483647"})));
    }
    #[test]
    fn invalid_int() {
        assert_eq!(rebuild_number(Int, "abc", false), Err("err_number_int32"));
        assert_eq!(rebuild_number(Int, "3000000000", false), Err("err_number_int32"));
        assert_eq!(rebuild_number(Int, "1.5", false), Err("err_number_int32"));
    }
    #[test]
    fn valid_long() {
        assert_eq!(rebuild_number(Long, "9000000000", false), Ok(json!({"$numberLong": "9000000000"})));
    }
    #[test]
    fn long_non_integer() {
        assert_eq!(rebuild_number(Long, "1.5", false), Err("err_number_integer"));
    }
    #[test]
    fn long_overflow() {
        assert_eq!(rebuild_number(Long, "99999999999999999999999", false), Err("err_number_int64_overflow"));
    }
    #[test]
    fn valid_double() {
        assert_eq!(rebuild_number(Double, "3.14", false), Ok(json!({"$numberDouble": "3.14"})));
    }
    #[test]
    fn double_empty_or_non_finite() {
        assert_eq!(rebuild_number(Double, "", false), Err("err_number_invalid"));
        assert_eq!(rebuild_number(Double, "abc", false), Err("err_number_invalid"));
    }
    #[test]
    fn valid_decimal() {
        assert_eq!(rebuild_number(Decimal, "123.45", false), Ok(json!({"$numberDecimal": "123.45"})));
        assert_eq!(rebuild_number(Decimal, "-7", false), Ok(json!({"$numberDecimal": "-7"})));
    }
    #[test]
    fn decimal_bad_format() {
        assert_eq!(rebuild_number(Decimal, "1.2.3", false), Err("err_number_decimal_invalid"));
    }
    #[test]
    fn double_prefer_bare() {
        assert_eq!(rebuild_number(Double, "1", true), Ok(json!(1)));
        assert_eq!(rebuild_number(Double, "3.14", true), Ok(json!(3.14)));
    }
    #[test]
    fn double_wraps_by_default() {
        assert_eq!(rebuild_number(Double, "1", false), Ok(json!({"$numberDouble": "1"})));
    }
    #[test]
    fn others_ignore_prefer_bare() {
        assert_eq!(rebuild_number(Int, "5", true), Ok(json!({"$numberInt": "5"})));
        assert_eq!(rebuild_number(Long, "5", true), Ok(json!({"$numberLong": "5"})));
        assert_eq!(rebuild_number(Decimal, "5", true), Ok(json!({"$numberDecimal": "5"})));
    }
}
