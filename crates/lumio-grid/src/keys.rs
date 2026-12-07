//! Slint key text → toolkit-independent key. Special keys arrive as the private-use code points
//! of `slint::platform::Key`.
use slint::platform::Key as SKey;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridKey {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Enter,
    Escape,
    Tab,
    Delete,
    Insert,
    F2,
    Char(char),
}

pub fn key_from_slint(text: &str) -> Option<GridKey> {
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let k = |sk: SKey| char::from(sk);
    Some(match c {
        _ if c == k(SKey::UpArrow) => GridKey::Up,
        _ if c == k(SKey::DownArrow) => GridKey::Down,
        _ if c == k(SKey::LeftArrow) => GridKey::Left,
        _ if c == k(SKey::RightArrow) => GridKey::Right,
        _ if c == k(SKey::Home) => GridKey::Home,
        _ if c == k(SKey::End) => GridKey::End,
        _ if c == k(SKey::PageUp) => GridKey::PageUp,
        _ if c == k(SKey::PageDown) => GridKey::PageDown,
        _ if c == k(SKey::Return) || c == '\r' || c == '\n' => GridKey::Enter,
        _ if c == k(SKey::Escape) => GridKey::Escape,
        _ if c == k(SKey::Tab) || c == k(SKey::Backtab) => GridKey::Tab,
        _ if c == k(SKey::Delete) => GridKey::Delete,
        _ if c == k(SKey::Insert) => GridKey::Insert,
        _ if c == k(SKey::F2) => GridKey::F2,
        _ if c.is_control() || ('\u{F700}'..='\u{F8FF}').contains(&c) => return None,
        _ => GridKey::Char(c),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_special_and_plain_keys() {
        assert_eq!(key_from_slint(&char::from(SKey::DownArrow).to_string()), Some(GridKey::Down));
        assert_eq!(key_from_slint(&char::from(SKey::Return).to_string()), Some(GridKey::Enter));
        assert_eq!(key_from_slint(&char::from(SKey::F2).to_string()), Some(GridKey::F2));
        assert_eq!(key_from_slint("j"), Some(GridKey::Char('j')));
        assert_eq!(key_from_slint(&char::from(SKey::Control).to_string()), None);
        assert_eq!(key_from_slint("ab"), None);
        assert_eq!(key_from_slint(""), None);
    }
}
