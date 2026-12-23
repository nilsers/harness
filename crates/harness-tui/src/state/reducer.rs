#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputState {
    pub text: String,
    pub cursor: usize,
}

impl InputState {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let cursor = text.chars().count();
        Self { text, cursor }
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
}
