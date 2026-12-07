//! GridFS file preview classification and decoding. Port of `gridfsPreview.ts`.
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::DecodePaddingMode;
use base64::{alphabet, Engine as _};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    Image,
    Pdf,
    Text,
    Unknown,
}

/// Mirror of the server-side preview cap in `lumio-core`; this is what gates the preview call.
pub const GRIDFS_PREVIEW_CAP_BYTES: u64 = 5 * 1024 * 1024;

const IMAGE_EXT_MIME: [(&str, &str); 7] = [
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("png", "image/png"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("bmp", "image/bmp"),
    ("svg", "image/svg+xml"),
];
const TEXT_EXT: [&str; 8] = ["txt", "md", "json", "csv", "log", "xml", "yaml", "yml"];

/// `filename.split(".").pop().toLowerCase()` (the whole name when it has no dot).
fn ext_of(filename: Option<&str>) -> Option<String> {
    filename.and_then(|f| f.rsplit('.').next()).filter(|e| !e.is_empty()).map(str::to_lowercase)
}

/// Prefers a MIME-shaped `content_type`, falls back to the filename extension.
pub fn classify_preview_kind(filename: Option<&str>, content_type: Option<&str>) -> PreviewKind {
    if let Some(ct) = content_type.map(str::to_lowercase).filter(|c| c.contains('/')) {
        if ct.starts_with("image/") {
            return PreviewKind::Image;
        }
        if ct == "application/pdf" {
            return PreviewKind::Pdf;
        }
        if ct.starts_with("text/") || ct == "application/json" {
            return PreviewKind::Text;
        }
    }
    match ext_of(filename).as_deref() {
        Some(e) if IMAGE_EXT_MIME.iter().any(|(x, _)| *x == e) => PreviewKind::Image,
        Some("pdf") => PreviewKind::Pdf,
        Some(e) if TEXT_EXT.contains(&e) => PreviewKind::Text,
        _ => PreviewKind::Unknown,
    }
}

/// `atob` + `TextDecoder("utf-8")`: whitespace and missing padding are tolerated, invalid UTF-8
/// becomes U+FFFD, a leading BOM is dropped. `None` where `atob` would throw.
pub fn base64_to_utf8_text(b64: &str) -> Option<String> {
    let engine = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let clean: String = b64.chars().filter(|c| !matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r')).collect();
    let bytes = engine.decode(clean).ok()?;
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// A concrete image MIME type for display (`image/*` is not usable): MIME-shaped `content_type`,
/// else by extension, else `application/octet-stream`.
pub fn image_mime_type(filename: Option<&str>, content_type: Option<&str>) -> String {
    if let Some(ct) = content_type.map(str::to_lowercase).filter(|c| c.starts_with("image/")) {
        return ct;
    }
    ext_of(filename)
        .and_then(|e| IMAGE_EXT_MIME.iter().find(|(x, _)| *x == e).map(|(_, m)| (*m).to_string()))
        .unwrap_or_else(|| "application/octet-stream".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;

    #[test]
    fn classifies_by_mime_first() {
        assert_eq!(classify_preview_kind(Some("x"), Some("image/png")), PreviewKind::Image);
        assert_eq!(classify_preview_kind(Some("x"), Some("application/pdf")), PreviewKind::Pdf);
        assert_eq!(classify_preview_kind(Some("x"), Some("text/plain")), PreviewKind::Text);
        assert_eq!(classify_preview_kind(Some("x"), Some("application/json")), PreviewKind::Text);
    }

    #[test]
    fn falls_back_to_extension() {
        assert_eq!(classify_preview_kind(Some("photo.JPG"), None), PreviewKind::Image);
        assert_eq!(classify_preview_kind(Some("doc.pdf"), None), PreviewKind::Pdf);
        assert_eq!(classify_preview_kind(Some("notes.md"), None), PreviewKind::Text);
        assert_eq!(classify_preview_kind(Some("photo.png"), Some("unknown")), PreviewKind::Image);
    }

    #[test]
    fn unknown_when_nothing_resolves() {
        assert_eq!(classify_preview_kind(Some("archive.zip"), None), PreviewKind::Unknown);
        assert_eq!(classify_preview_kind(None, None), PreviewKind::Unknown);
    }

    #[test]
    fn decodes_ascii() {
        assert_eq!(base64_to_utf8_text(&STANDARD.encode("hello world")).as_deref(), Some("hello world"));
    }

    #[test]
    fn decodes_utf8_not_latin1() {
        let text = "Xin chào, đây là tiếng Việt.";
        let b64 = STANDARD.encode(text.as_bytes());
        assert_eq!(base64_to_utf8_text(&b64).as_deref(), Some(text));
        // A Latin-1 reading (what a bare atob() gives) would differ.
        let latin1: String = text.as_bytes().iter().map(|b| char::from(*b)).collect();
        assert_ne!(latin1, text);
        assert_eq!(base64_to_utf8_text("!!"), None);
    }

    #[test]
    fn image_mime_types() {
        assert_eq!(image_mime_type(Some("x"), Some("image/png")), "image/png");
        for (f, m) in [
            ("photo.jpg", "image/jpeg"),
            ("photo.jpeg", "image/jpeg"),
            ("photo.png", "image/png"),
            ("photo.gif", "image/gif"),
            ("photo.webp", "image/webp"),
            ("photo.bmp", "image/bmp"),
            ("icon.svg", "image/svg+xml"),
        ] {
            assert_eq!(image_mime_type(Some(f), None), m);
        }
        assert_eq!(image_mime_type(Some("mystery"), None), "application/octet-stream");
    }
}
