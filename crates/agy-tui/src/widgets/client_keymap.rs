#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChordKey {
    Char(char),
    Space,
    Enter,
    Esc,
    Backspace,
    Delete,
    Tab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyChord {
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub key: ChordKey,
}

impl KeyChord {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
        if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
            return None;
        }

        let mut alt = false;
        let mut ctrl = false;
        let mut shift = false;

        for modifier in &parts[..parts.len() - 1] {
            match modifier.to_ascii_lowercase().as_str() {
                "alt" | "opt" | "option" => alt = true,
                "ctrl" | "control" => ctrl = true,
                "shift" => shift = true,
                _ => return None,
            }
        }

        let key_token = parts[parts.len() - 1];
        let key = match key_token.to_ascii_lowercase().as_str() {
            "space" => ChordKey::Space,
            "enter" | "return" => ChordKey::Enter,
            "esc" | "escape" => ChordKey::Esc,
            "backspace" => ChordKey::Backspace,
            "delete" | "del" => ChordKey::Delete,
            "tab" => ChordKey::Tab,
            "up" => ChordKey::Up,
            "down" => ChordKey::Down,
            "left" => ChordKey::Left,
            "right" => ChordKey::Right,
            "home" => ChordKey::Home,
            "end" => ChordKey::End,
            "pageup" | "pgup" => ChordKey::PageUp,
            "pagedown" | "pgdn" => ChordKey::PageDown,
            _ => {
                let mut chars = key_token.chars();
                let ch = chars.next()?;
                if chars.next().is_some() {
                    return None;
                }
                ChordKey::Char(ch.to_ascii_lowercase())
            }
        };

        Some(Self {
            alt,
            ctrl,
            shift,
            key,
        })
    }

    pub fn matches_key_parts(&self, alt: bool, ctrl: bool, shift: bool, key: ChordKey) -> bool {
        let norm_key = match key {
            ChordKey::Char(c) => ChordKey::Char(c.to_ascii_lowercase()),
            other => other,
        };
        self.alt == alt && self.ctrl == ctrl && self.shift == shift && self.key == norm_key
    }
}

pub fn matches_keymap_str(
    spec: &str,
    alt: bool,
    ctrl: bool,
    shift: bool,
    key: ChordKey,
) -> bool {
    KeyChord::parse(spec).is_some_and(|chord| chord.matches_key_parts(alt, ctrl, shift, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_chord_parses_modifiers_and_special_keys() {
        assert_eq!(
            KeyChord::parse("alt+space"),
            Some(KeyChord {
                alt: true,
                ctrl: false,
                shift: false,
                key: ChordKey::Space,
            })
        );
        assert_eq!(
            KeyChord::parse("Ctrl+Shift+S"),
            Some(KeyChord {
                alt: false,
                ctrl: true,
                shift: true,
                key: ChordKey::Char('s'),
            })
        );
        assert_eq!(
            KeyChord::parse("alt+,"),
            Some(KeyChord {
                alt: true,
                ctrl: false,
                shift: false,
                key: ChordKey::Char(','),
            })
        );
        assert_eq!(
            KeyChord::parse("ctrl+end"),
            Some(KeyChord {
                alt: false,
                ctrl: true,
                shift: false,
                key: ChordKey::End,
            })
        );
        assert_eq!(KeyChord::parse(""), None);
        assert_eq!(KeyChord::parse("alt+unknownkey"), None);
    }

    #[test]
    fn matches_key_parts_and_keymap_str() {
        let chord = KeyChord::parse("Ctrl+Shift+S").unwrap();
        assert!(chord.matches_key_parts(false, true, true, ChordKey::Char('s')));
        assert!(chord.matches_key_parts(false, true, true, ChordKey::Char('S')));
        assert!(!chord.matches_key_parts(true, true, true, ChordKey::Char('s')));
        assert!(!chord.matches_key_parts(false, true, false, ChordKey::Char('s')));
        assert!(matches_keymap_str(
            "alt+space",
            true,
            false,
            false,
            ChordKey::Space
        ));
        assert!(matches_keymap_str(
            "Alt+P",
            true,
            false,
            false,
            ChordKey::Char('P')
        ));
        assert!(!matches_keymap_str(
            "alt+unknownkey",
            true,
            false,
            false,
            ChordKey::Char('u')
        ));
        assert!(!matches_keymap_str("", false, false, false, ChordKey::Enter));
    }
}
