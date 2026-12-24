//! A single-line text input: cursor, editing keys, optional history.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthChar;

#[derive(Debug, Clone, Default)]
pub struct LineInput {
    chars: Vec<char>,
    cursor: usize,
    pub placeholder: String,
    history: Vec<String>,
    history_pos: usize,
}

fn width_of(chars: &[char]) -> usize {
    chars
        .iter()
        .map(|c| UnicodeWidthChar::width(*c).unwrap_or(0))
        .sum()
}

impl LineInput {
    pub fn new(placeholder: &str) -> Self {
        Self {
            placeholder: placeholder.to_string(),
            ..Self::default()
        }
    }

    pub fn with_value(placeholder: &str, value: &str) -> Self {
        let mut input = Self::new(placeholder);
        input.set_value(value);
        input
    }

    pub fn value(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn set_value(&mut self, value: &str) {
        self.chars = value.chars().collect();
        self.cursor = self.chars.len();
    }

    pub fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    pub fn insert_str(&mut self, text: &str) {
        for c in text.chars() {
            let c = if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else {
                c
            };
            if !c.is_control() {
                self.chars.insert(self.cursor, c);
                self.cursor += 1;
            }
        }
    }

    /// Handle an editing key. Returns whether the key was consumed; Enter,
    /// Tab, Esc and the history keys are left to the caller.
    pub fn edit(&mut self, key: &KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char(c) if !ctrl && !alt => {
                self.chars.insert(self.cursor, c);
                self.cursor += 1;
            }
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.chars.remove(self.cursor);
            }
            KeyCode::Delete if self.cursor < self.chars.len() => {
                self.chars.remove(self.cursor);
            }
            KeyCode::Left if ctrl => self.cursor = self.word_start(),
            KeyCode::Right if ctrl => self.cursor = self.word_end(),
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.chars.len()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.chars.len(),
            KeyCode::Char('u') if ctrl => {
                self.chars.drain(..self.cursor);
                self.cursor = 0;
            }
            KeyCode::Char('k') if ctrl => self.chars.truncate(self.cursor),
            KeyCode::Char('w') if ctrl => {
                let start = self.word_start();
                self.chars.drain(start..self.cursor);
                self.cursor = start;
            }
            KeyCode::Backspace | KeyCode::Delete => {}
            _ => return false,
        }
        true
    }

    fn word_start(&self) -> usize {
        let mut i = self.cursor;
        while i > 0 && self.chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !self.chars[i - 1].is_whitespace() {
            i -= 1;
        }
        i
    }

    fn word_end(&self) -> usize {
        let mut i = self.cursor;
        while i < self.chars.len() && self.chars[i].is_whitespace() {
            i += 1;
        }
        while i < self.chars.len() && !self.chars[i].is_whitespace() {
            i += 1;
        }
        i
    }

    // ---------------------------------------------------------- history
    pub fn remember(&mut self, value: &str) {
        if !value.is_empty() {
            self.history.push(value.to_string());
        }
        self.history_pos = self.history.len();
    }

    pub fn has_history(&self) -> bool {
        !self.history.is_empty()
    }

    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        self.history_pos = self.history_pos.saturating_sub(1);
        let value = self.history[self.history_pos].clone();
        self.set_value(&value);
    }

    pub fn history_next(&mut self) {
        if self.history.is_empty() {
            return;
        }
        self.history_pos = (self.history_pos + 1).min(self.history.len());
        let value = self
            .history
            .get(self.history_pos)
            .cloned()
            .unwrap_or_default();
        self.set_value(&value);
    }

    // ----------------------------------------------------------- display
    /// The slice of text visible in `width` columns, the cursor's column
    /// within it, and whether it's the placeholder rather than real text.
    pub fn view(&self, width: usize) -> (String, usize, bool) {
        if self.chars.is_empty() {
            let shown: String = self.placeholder.chars().take(width).collect();
            return (shown, 0, true);
        }
        // Scroll so the cursor is always inside the visible window.
        let mut start = 0;
        while start < self.cursor && width_of(&self.chars[start..self.cursor]) + 1 > width {
            start += 1;
        }
        let mut shown = String::new();
        let mut used = 0;
        for c in &self.chars[start..] {
            let w = UnicodeWidthChar::width(*c).unwrap_or(0);
            if used + w > width {
                break;
            }
            shown.push(*c);
            used += w;
        }
        (shown, width_of(&self.chars[start..self.cursor]), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn type_text(input: &mut LineInput, text: &str) {
        for c in text.chars() {
            input.edit(&key(KeyCode::Char(c)));
        }
    }

    #[test]
    fn edits_at_the_cursor() {
        let mut i = LineInput::new("");
        type_text(&mut i, "helo");
        i.edit(&key(KeyCode::Left));
        i.edit(&key(KeyCode::Char('l')));
        assert_eq!(i.value(), "hello");
        i.edit(&key(KeyCode::Home));
        i.edit(&key(KeyCode::Delete));
        assert_eq!(i.value(), "ello");
        i.edit(&key(KeyCode::End));
        i.edit(&key(KeyCode::Backspace));
        assert_eq!(i.value(), "ell");
    }

    #[test]
    fn readline_style_kills_and_word_jumps() {
        let mut i = LineInput::with_value("", "say hello world");
        i.edit(&ctrl('w'));
        assert_eq!(i.value(), "say hello ");
        i.edit(&key(KeyCode::Home));
        i.edit(&KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
        i.edit(&ctrl('k'));
        assert_eq!(i.value(), "say");
        i.edit(&ctrl('u'));
        assert!(i.is_empty());
    }

    #[test]
    fn history_walks_back_and_forward_then_returns_to_empty() {
        let mut i = LineInput::new("");
        i.remember("one");
        i.remember("two");
        i.history_prev();
        assert_eq!(i.value(), "two");
        i.history_prev();
        i.history_prev();
        assert_eq!(i.value(), "one", "stops at the oldest entry");
        i.history_next();
        i.history_next();
        assert_eq!(i.value(), "", "past the newest is a blank line");
    }

    #[test]
    fn view_scrolls_to_keep_the_cursor_visible() {
        let i = LineInput::with_value("type here", "abcdefghij");
        let (shown, col, placeholder) = i.view(5);
        assert_eq!(
            (shown.as_str(), col, placeholder),
            ("ghij", 4, false),
            "cursor needs its own cell"
        );
        assert_eq!(
            LineInput::new("type here").view(4),
            ("type".to_string(), 0, true)
        );
    }

    #[test]
    fn paste_flattens_newlines_and_wide_chars_count_double() {
        let mut i = LineInput::new("");
        i.insert_str("a\nb\tc");
        assert_eq!(i.value(), "a b c");
        let wide = LineInput::with_value("", "日本");
        assert_eq!(wide.view(10).1, 4);
    }
}
