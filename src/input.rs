//! Single-line text input, shared by the command line and dialogs.
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Default, Clone)]
pub struct TextInput {
    pub text: String,
    pub cur: usize, // byte index, always on a char boundary
}

impl TextInput {
    pub fn new(s: impl Into<String>) -> Self {
        let text = s.into();
        TextInput { cur: text.len(), text }
    }

    pub fn set(&mut self, s: String) {
        *self = TextInput::new(s);
    }

    pub fn take(&mut self) -> String {
        self.cur = 0;
        std::mem::take(&mut self.text)
    }

    pub fn insert(&mut self, s: &str) {
        self.text.insert_str(self.cur, s);
        self.cur += s.len();
    }

    /// Chars before the cursor (screen column, for ASCII-width text).
    pub fn col(&self) -> usize {
        self.text[..self.cur].chars().count()
    }

    fn prev(&self) -> usize {
        self.text[..self.cur].char_indices().last().map_or(0, |(i, _)| i)
    }
    fn next(&self) -> usize {
        self.cur + self.text[self.cur..].chars().next().map_or(0, char::len_utf8)
    }
    fn word_left(&self) -> usize {
        let left = self.text[..self.cur].trim_end();
        left.rfind(' ').map_or(0, |i| i + 1)
    }
    fn word_right(&self) -> usize {
        let rest = &self.text[self.cur..];
        let skip = rest.len() - rest.trim_start().len();
        rest[skip..].find(' ').map_or(self.text.len(), |i| self.cur + skip + i)
    }

    /// Apply an editing key. `full`: also Home/End/Ctrl-A/E/U/K and plain chars; the command line passes
    /// false for those because the panel owns Home/End/Ctrl-U and it handles + - * itself.
    /// Returns false if the key isn't an editing key.
    pub fn edit(&mut self, k: &KeyEvent, full: bool) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        match k.code {
            KeyCode::Left if ctrl => self.cur = self.word_left(),
            KeyCode::Right if ctrl => self.cur = self.word_right(),
            KeyCode::Char('b') if alt => self.cur = self.word_left(),
            KeyCode::Char('f') if alt => self.cur = self.word_right(),
            KeyCode::Left => self.cur = self.prev(),
            KeyCode::Right => self.cur = self.next(),
            KeyCode::Backspace => {
                let p = self.prev();
                self.text.replace_range(p..self.cur, "");
                self.cur = p;
            }
            KeyCode::Delete => {
                let n = self.next();
                self.text.replace_range(self.cur..n, "");
            }
            KeyCode::Char('w') if ctrl => {
                let p = self.word_left();
                self.text.replace_range(p..self.cur, "");
                self.cur = p;
            }
            _ if !full => return false,
            KeyCode::Home => self.cur = 0,
            KeyCode::Char('a') if ctrl => self.cur = 0,
            KeyCode::End => self.cur = self.text.len(),
            KeyCode::Char('e') if ctrl => self.cur = self.text.len(),
            KeyCode::Char('u') if ctrl => {
                self.text.replace_range(..self.cur, "");
                self.cur = 0;
            }
            KeyCode::Char('k') if ctrl => self.text.truncate(self.cur),
            KeyCode::Char(c) if !ctrl && !alt => self.insert(c.encode_utf8(&mut [0; 4])),
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(t: &mut TextInput, code: KeyCode, m: KeyModifiers) {
        assert!(t.edit(&KeyEvent::new(code, m), true));
    }

    #[test]
    fn editing() {
        let (n, c) = (KeyModifiers::NONE, KeyModifiers::CONTROL);
        let mut t = TextInput::new("cp řeka dest");
        press(&mut t, KeyCode::Left, c); // before "dest"
        assert_eq!(t.cur, 9);
        press(&mut t, KeyCode::Left, n);
        press(&mut t, KeyCode::Backspace, n); // eats 'a'
        assert_eq!(t.text, "cp řek dest");
        press(&mut t, KeyCode::Backspace, n); // one char at a time: 'k', 'e', then 2-byte 'ř'
        press(&mut t, KeyCode::Backspace, n);
        press(&mut t, KeyCode::Backspace, n);
        assert_eq!(t.text, "cp  dest");
        press(&mut t, KeyCode::Char('x'), n);
        assert_eq!((t.text.as_str(), t.col()), ("cp x dest", 4));
        press(&mut t, KeyCode::Right, c); // to the end of "dest"
        assert_eq!(t.cur, t.text.len());
        press(&mut t, KeyCode::Char('w'), c);
        assert_eq!(t.text, "cp x ");
        press(&mut t, KeyCode::Home, n);
        press(&mut t, KeyCode::Delete, n);
        assert_eq!(t.text, "p x ");
        press(&mut t, KeyCode::Char('k'), c);
        assert_eq!((t.text.as_str(), t.cur), ("", 0));
        assert!(!t.edit(&KeyEvent::new(KeyCode::Home, n), false));
    }
}
