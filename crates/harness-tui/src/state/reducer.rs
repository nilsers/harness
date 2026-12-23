#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputState {
    pub text: String,
    pub cursor: usize,
    pub history: Vec<String>,
    pub history_index: Option<usize>,
    pub draft: Option<String>,
}

impl InputState {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let cursor = text.chars().count();
        Self {
            text,
            cursor,
            history: Vec::new(),
            history_index: None,
            draft: None,
        }
    }

    fn byte_index(&self, char_index: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_index)
            .map(|(index, _)| index)
            .unwrap_or(self.text.len())
    }

    pub fn insert(&mut self, value: char) {
        let index = self.byte_index(self.cursor.min(self.text.chars().count()));
        self.text.insert(index, value);
        self.cursor += 1;
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let start = self.byte_index(self.cursor - 1);
        let end = self.byte_index(self.cursor);
        self.text.replace_range(start..end, "");
        self.cursor -= 1;
    }

    pub fn delete(&mut self) {
        let len = self.text.chars().count();
        if self.cursor >= len {
            return;
        }
        let start = self.byte_index(self.cursor);
        let end = self.byte_index(self.cursor + 1);
        self.text.replace_range(start..end, "");
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.text.chars().count());
    }

    pub fn from_app(app: &crate::state::App) -> Self {
        Self {
            text: app.input.clone(),
            cursor: app.cursor,
            history: app.history.clone(),
            history_index: app.history_idx,
            draft: app.history_draft.clone(),
        }
    }

    pub fn apply_to(&self, app: &mut crate::state::App) {
        app.input = self.text.clone();
        app.cursor = self.cursor.min(self.text.chars().count());
        app.history = self.history.clone();
        app.history_idx = self.history_index;
        app.history_draft = self.draft.clone();
    }

    pub fn reduce(&mut self, key: crossterm::event::KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};
        match key.code {
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.insert(c);
            }
            KeyCode::Backspace if !self.text.is_empty() => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.move_left(),
            KeyCode::Right => self.move_right(),
            KeyCode::Up => {
                return self.previous_history();
            }
            KeyCode::Down => {
                return self.next_history();
            }
            _ => return false,
        }
        true
    }

    pub fn previous_history(&mut self) -> bool {
        if self.history.is_empty() {
            return false;
        }
        match self.history_index {
            Some(index) if index > 0 => {
                self.history_index = Some(index - 1);
                self.text = self.history[index - 1].clone();
                self.cursor = self.text.chars().count();
                true
            }
            Some(_) => false,
            None => {
                self.draft = Some(self.text.clone());
                self.history_index = Some(self.history.len() - 1);
                self.text = self.history[self.history.len() - 1].clone();
                self.cursor = self.text.chars().count();
                true
            }
        }
    }

    pub fn next_history(&mut self) -> bool {
        let Some(index) = self.history_index else {
            return false;
        };
        if index + 1 < self.history.len() {
            self.history_index = Some(index + 1);
            self.text = self.history[index + 1].clone();
            self.cursor = self.text.chars().count();
            true
        } else {
            self.text = self.draft.take().unwrap_or_default();
            self.cursor = self.text.chars().count();
            self.history_index = None;
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::InputState;

    #[test]
    fn editing_preserves_utf8_boundaries() {
        let mut state = InputState::new("a🚀b");
        state.move_left();
        state.backspace();
        assert_eq!(state.text, "ab");
        state.insert('é');
        assert_eq!(state.text, "aéb");
        state.delete();
        assert_eq!(state.text, "aé");
    }

    #[test]
    fn cursor_clamps_to_character_boundaries() {
        let mut state = InputState::new("a🚀b");
        state.move_left();
        state.move_left();
        state.move_left();
        state.move_left();
        assert_eq!(state.cursor, 0);
        state.move_right();
        assert_eq!(state.cursor, 1);
        state.move_right();
        assert_eq!(state.cursor, 2);
    }

    #[test]
    fn history_restores_the_draft() {
        let mut state = InputState::new("draft 🚀");
        state.history = vec!["first".to_string(), "second é".to_string()];
        assert!(state.previous_history());
        assert_eq!(state.text, "second é");
        assert!(state.previous_history());
        assert_eq!(state.text, "first");
        assert!(state.next_history());
        assert_eq!(state.text, "second é");
        assert!(state.next_history());
        assert_eq!(state.text, "draft 🚀");
        assert_eq!(state.history_index, None);
    }
}
