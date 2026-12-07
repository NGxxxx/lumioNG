//! Reversible obfuscation of saved secrets (XOR against a fixed key, base64-wrapped). HeidiSQL-style:
//! defeats casual disk reading, not a determined local attacker. Port of
//! `legacy/web/src/lib/domain/secret.ts` — the `*Enc` fields of `connections.json` (and what the
//! keychain holds for them) are in this format, so it must stay byte-compatible.

use base64::alphabet;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use base64::engine::DecodePaddingMode;
use base64::Engine;

const KEY: &[u8] = b"lumiong-v1-obfuscation-key";

/// `atob` is "forgiving": padding optional, trailing bits ignored, ASCII whitespace skipped.
const FORGIVING: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent).with_decode_allow_trailing_bits(true),
);

fn xor(bytes: &[u8]) -> Vec<u8> {
    bytes.iter().enumerate().map(|(i, b)| b ^ KEY[i % KEY.len()]).collect()
}

pub fn obfuscate(plain: &str) -> String {
    if plain.is_empty() {
        return String::new();
    }
    STANDARD.encode(xor(plain.as_bytes()))
}

/// `enc` is not base64 (where JS `atob` throws).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidSecret;

/// Inverse of [`obfuscate`]. Invalid UTF-8 after the XOR becomes U+FFFD, like JS `TextDecoder`.
pub fn deobfuscate(enc: &str) -> Result<String, InvalidSecret> {
    if enc.is_empty() {
        return Ok(String::new());
    }
    let compact: String = enc.chars().filter(|c| !matches!(c, '\t' | '\n' | '\u{c}' | '\r' | ' ')).collect();
    let bytes = FORGIVING.decode(compact).map_err(|_| InvalidSecret)?;
    Ok(String::from_utf8_lossy(&xor(&bytes)).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_ascii() {
        assert_eq!(deobfuscate(&obfuscate("hunter2")).unwrap(), "hunter2");
    }
    #[test]
    fn round_trips_unicode() {
        assert_eq!(deobfuscate(&obfuscate("pä$$wörd—🔐")).unwrap(), "pä$$wörd—🔐");
    }
    #[test]
    fn empty_maps_to_empty_both_ways() {
        assert_eq!(obfuscate(""), "");
        assert_eq!(deobfuscate("").unwrap(), "");
    }
    #[test]
    fn actually_transforms() {
        assert_ne!(obfuscate("hunter2"), "hunter2");
    }
    // Rust-only: pins the exact format the 0.6.0 frontend wrote (btoa of the XOR bytes).
    #[test]
    fn matches_the_legacy_wire_format() {
        // "a" ^ 'l' (0x6c) = 0x0d → "DQ=="
        assert_eq!(obfuscate("a"), "DQ==");
        assert_eq!(deobfuscate("DQ").unwrap(), "a");
        assert_eq!(deobfuscate(" DQ==\n").unwrap(), "a");
        assert_eq!(deobfuscate("not base64!"), Err(InvalidSecret));
    }
}
