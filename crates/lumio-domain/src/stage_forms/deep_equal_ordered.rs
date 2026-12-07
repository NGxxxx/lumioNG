//! Deep equality where object key ORDER must match too. Port of `deepEqualOrdered.ts`.

use serde_json::Value;

/// Like `toEqual`, plus key order. Numbers compare by value (JS has one number type: `1 == 1.0`).
pub fn deep_equal_ordered(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| deep_equal_ordered(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|((ka, va), (kb, vb))| ka == kb && deep_equal_ordered(va, vb))
        }
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn equal_values() {
        assert!(deep_equal_ordered(&json!({"a": [1, {"b": 2}]}), &json!({"a": [1, {"b": 2}]})));
        assert!(deep_equal_ordered(&Value::Null, &Value::Null));
    }
    #[test]
    fn key_order_matters() {
        assert!(!deep_equal_ordered(&json!({"a": 1, "b": 2}), &json!({"b": 2, "a": 1})));
        assert!(!deep_equal_ordered(&json!({"x": {"a": 1, "b": 2}}), &json!({"x": {"b": 2, "a": 1}})));
    }
    #[test]
    fn differences() {
        assert!(!deep_equal_ordered(&json!([1]), &json!([1, 2])));
        assert!(!deep_equal_ordered(&json!({"a": 1}), &json!({"a": 1, "b": 2})));
        assert!(!deep_equal_ordered(&json!([]), &json!({})));
        assert!(!deep_equal_ordered(&json!(1), &json!("1")));
    }
    // Rust-only: integer and float JSON numbers of equal value are equal (as in JS).
    #[test]
    fn int_and_float_of_equal_value_are_equal() {
        assert!(deep_equal_ordered(&json!(1), &json!(1.0)));
    }
}
