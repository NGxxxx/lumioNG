//! Exact ports of the few JavaScript built-ins the legacy domain code leans on, so ported logic
//! keeps byte-for-byte the same output (URIs written by 0.6.0 must parse the same way).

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
/// (ASSUMPTION: JS would keep an imprecise float; every caller range-checks ports anyway).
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

/// Length of `s` in UTF-16 code units (JavaScript `String.prototype.length`).
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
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
