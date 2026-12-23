#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitKind {
    Empty,
    Shell(String),
    Prompt { text: String, has_images: bool },
}

pub fn classify_submit(input: &str, has_images: bool) -> SubmitKind {
    if input.trim().is_empty() && !has_images {
        return SubmitKind::Empty;
    }
    if let Some(command) = input.trim().strip_prefix('!') {
        return SubmitKind::Shell(command.trim().to_string());
    }
    SubmitKind::Prompt {
        text: input.to_string(),
        has_images,
    }
}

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

    pub fn delete_word_back(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let chars: Vec<char> = self.text.chars().collect();
        let mut start = self.cursor.min(chars.len());
        while start > 0 && chars[start - 1].is_whitespace() {
            start -= 1;
        }
        while start > 0 && !chars[start - 1].is_whitespace() {
            start -= 1;
        }
        let byte_start = self.byte_index(start);
        let byte_end = self.byte_index(self.cursor);
        self.text.replace_range(byte_start..byte_end, "");
        self.cursor = start;
    }

    pub fn kill_to_start(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let end = self.byte_index(self.cursor);
        self.text.replace_range(..end, "");
        self.cursor = 0;
    }

    pub fn kill_to_end(&mut self) {
        let start = self.byte_index(self.cursor);
        self.text.truncate(start);
    }

    pub fn move_word_left(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let mut position = self.cursor.min(chars.len());
        while position > 0 && chars[position - 1].is_whitespace() {
            position -= 1;
        }
        while position > 0 && !chars[position - 1].is_whitespace() {
            position -= 1;
        }
        self.cursor = position;
    }

    pub fn move_word_right(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let mut position = self.cursor.min(chars.len());
        while position < chars.len() && chars[position].is_whitespace() {
            position += 1;
        }
        while position < chars.len() && !chars[position].is_whitespace() {
            position += 1;
        }
        self.cursor = position;
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.text.chars().count();
    }

    pub fn move_word_end(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let len = chars.len();
        let mut pos = self.cursor.min(len);
        if pos > 0 && !chars[pos - 1].is_whitespace() {
            pos -= 1;
        }
        while pos < len && chars[pos].is_whitespace() {
            pos += 1;
        }
        while pos + 1 < len && !chars[pos + 1].is_whitespace() {
            pos += 1;
        }
        self.cursor = pos;
    }

    pub fn move_logical_line_start(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let mut pos = self.cursor.min(chars.len());
        while pos > 0 && chars[pos - 1] != '\n' {
            pos -= 1;
        }
        self.cursor = pos;
    }

    pub fn move_logical_line_end(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let mut pos = self.cursor.min(chars.len());
        while pos < chars.len() && chars[pos] != '\n' {
            pos += 1;
        }
        self.cursor = pos;
    }

    pub fn delete_logical_line(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let len = chars.len();
        let cursor = self.cursor.min(len);
        let mut line_start = cursor;
        while line_start > 0 && chars[line_start - 1] != '\n' {
            line_start -= 1;
        }
        let mut line_end = cursor;
        while line_end < len && chars[line_end] != '\n' {
            line_end += 1;
        }
        if line_end < len {
            line_end += 1;
        }
        let byte_start = self.byte_index(line_start);
        let byte_end = self.byte_index(line_end);
        self.text.replace_range(byte_start..byte_end, "");
        let new_len = self.text.chars().count();
        self.cursor = line_start.min(new_len);
        if self.cursor > 0 && self.cursor == new_len {
            self.cursor = 0;
        }
    }

    pub fn from_app(app: &crate::state::UiState) -> Self {
        Self {
            text: app.input.clone(),
            cursor: app.cursor,
            history: app.history.clone(),
            history_index: app.history_idx,
            draft: app.history_draft.clone(),
        }
    }

    pub fn apply_to(&self, app: &mut crate::state::UiState) {
        app.input = self.text.clone();
        app.cursor = self.cursor.min(self.text.chars().count());
        app.history = self.history.clone();
        app.history_idx = self.history_index;
        app.history_draft = self.draft.clone();
    }

    pub fn reduce(&mut self, key: crossterm::event::KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};
        match key.code {
            KeyCode::Char('w') if key.modifiers == KeyModifiers::CONTROL => {
                self.delete_word_back();
            }
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                self.kill_to_start();
            }
            KeyCode::Char('k') if key.modifiers == KeyModifiers::CONTROL => {
                self.kill_to_end();
            }
            KeyCode::Char('b') if key.modifiers == KeyModifiers::ALT => {
                self.move_word_left();
            }
            KeyCode::Char('f') if key.modifiers == KeyModifiers::ALT => {
                self.move_word_right();
            }
            KeyCode::Left if key.modifiers == KeyModifiers::ALT => {
                self.move_word_left();
            }
            KeyCode::Right if key.modifiers == KeyModifiers::ALT => {
                self.move_word_right();
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.insert(c);
            }
            KeyCode::Backspace if !self.text.is_empty() => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.move_left(),
            KeyCode::Right => self.move_right(),
            KeyCode::Home => self.move_home(),
            KeyCode::End => self.move_end(),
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
mod submit_tests {
    use super::{classify_submit, SubmitKind};

    #[test]
    fn classifies_empty_shell_and_prompt_submissions() {
        assert_eq!(classify_submit("  ", false), SubmitKind::Empty);
        assert_eq!(
            classify_submit("! echo hi", false),
            SubmitKind::Shell("echo hi".to_string())
        );
        assert_eq!(
            classify_submit("hello 🚀", true),
            SubmitKind::Prompt {
                text: "hello 🚀".to_string(),
                has_images: true,
            }
        );
        assert_eq!(
            classify_submit("!   ", false),
            SubmitKind::Shell(String::new())
        );
        assert_eq!(
            classify_submit("", true),
            SubmitKind::Prompt {
                text: String::new(),
                has_images: true,
            }
        );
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

    #[test]
    fn home_end_and_alt_arrows_preserve_utf8() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut state = InputState::new("one two 🚀");
        assert!(state.reduce(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)));
        assert_eq!(state.cursor, 0);
        assert!(state.reduce(KeyEvent::new(KeyCode::End, KeyModifiers::NONE)));
        assert_eq!(state.cursor, state.text.chars().count());
        assert!(state.reduce(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT)));
        assert_eq!(state.cursor, 8);
        assert!(state.reduce(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT)));
        assert_eq!(state.cursor, state.text.chars().count());
    }

    #[test]
    fn vim_motions_and_line_deletion_preserve_utf8() {
        let mut state = InputState::new("one two\nthree 🚀");
        state.cursor = 4;
        state.move_logical_line_end();
        assert_eq!(state.cursor, 7);
        state.move_word_end();
        assert_eq!(state.cursor, 6);
        state.move_logical_line_start();
        assert_eq!(state.cursor, 0);
        state.delete_logical_line();
        assert_eq!(state.text, "three 🚀");
        assert_eq!(state.cursor, 0);
        state.move_right();
        state.delete();
        assert_eq!(state.text, "tree 🚀");
    }

    #[test]
    fn control_and_alt_editing_preserve_utf8() {
        let mut state = InputState::new("one two 🚀");
        state.move_word_left();
        assert_eq!(state.cursor, 8);
        state.delete_word_back();
        assert_eq!(state.text, "one 🚀");
        state.kill_to_end();
        assert_eq!(state.text, "one ");
        state.kill_to_start();
        assert_eq!(state.text, "");
    }
}
