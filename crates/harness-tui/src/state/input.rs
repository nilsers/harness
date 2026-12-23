use super::UiState;

impl UiState {
    pub fn move_cursor_vertical(&mut self, delta: isize) -> bool {
        let width = self.last_input_width.max(1);
        let visual = crate::ui::compute_visual_input_lines(&self.input, width);
        if visual.len() <= 1 {
            return false;
        }
        let total_chars = self.input.chars().count();
        let cursor = self.cursor.min(total_chars);
        let mut cur_row = visual.len() - 1;
        let mut cur_col = 0usize;
        for (idx, (_, start, end)) in visual.iter().enumerate() {
            if cursor >= *start && cursor <= *end {
                cur_row = idx;
                cur_col = cursor - *start;
                if cur_col == width && idx + 1 < visual.len() && visual[idx + 1].1 == cursor {
                    cur_row = idx + 1;
                    cur_col = 0;
                }
                break;
            }
        }
        let target_row = cur_row as isize + delta;
        if target_row < 0 || target_row >= visual.len() as isize {
            return false;
        }
        let (_, start, end) = visual[target_row as usize];
        let row_len = end - start;
        self.cursor = start + cur_col.min(row_len);
        true
    }

    pub(crate) fn insert_char(&mut self, c: char) {
        let byte_idx = self.char_to_byte_index(self.cursor);
        self.input.insert(byte_idx, c);
        self.cursor += 1;
        self.slash_selected = 0;
        self.mention_selected = 0;
        self.mention_dismissed = false;
    }

    pub(crate) fn insert_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
        let text = if self.rename_mode.is_some() {
            normalized.replace('\n', " ")
        } else {
            normalized
        };
        let byte_idx = self.char_to_byte_index(self.cursor);
        self.input.insert_str(byte_idx, &text);
        self.cursor += text.chars().count();
        self.slash_selected = 0;
        self.mention_selected = 0;
        self.mention_dismissed = false;
    }

    pub(crate) fn backspace(&mut self) {
        if self.cursor > 0 {
            let start = self.char_to_byte_index(self.cursor - 1);
            let end = self.char_to_byte_index(self.cursor);
            self.input.replace_range(start..end, "");
            self.cursor -= 1;
            self.slash_selected = 0;
            self.mention_selected = 0;
            self.mention_dismissed = false;
        }
    }

    pub(crate) fn delete_char(&mut self) {
        let len = self.input.chars().count();
        if self.cursor < len {
            let start = self.char_to_byte_index(self.cursor);
            let end = self.char_to_byte_index(self.cursor + 1);
            self.input.replace_range(start..end, "");
            self.slash_selected = 0;
            self.mention_selected = 0;
            self.mention_dismissed = false;
        }
    }

    fn char_to_byte_index(&self, char_idx: usize) -> usize {
        self.input
            .char_indices()
            .nth(char_idx)
            .map(|(i, _)| i)
            .unwrap_or(self.input.len())
    }
}
