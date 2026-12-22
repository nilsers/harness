use crossterm::event::{KeyCode, KeyEvent};

use crate::tui::state::{App, VimMode};

fn logical_line_start(input: &str, cursor: usize) -> usize {
    let chars: Vec<char> = input.chars().collect();
    let mut pos = cursor.min(chars.len());
    while pos > 0 && chars[pos - 1] != '\n' {
        pos -= 1;
    }
    pos
}

fn logical_line_end(input: &str, cursor: usize) -> usize {
    let chars: Vec<char> = input.chars().collect();
    let mut pos = cursor.min(chars.len());
    while pos < chars.len() && chars[pos] != '\n' {
        pos += 1;
    }
    pos
}

pub(super) fn handle_vim_normal_key(app: &mut App, key: KeyEvent) -> bool {
    if let Some(pending) = app.vim_pending_op.take() {
        if key.modifiers.is_empty() {
            match (pending, key.code) {
                ('d', KeyCode::Char('d')) => {
                    app.delete_line();
                    return true;
                }
                ('g', KeyCode::Char('g')) => {
                    app.scroll_to_top();
                    return true;
                }
                _ => {}
            }
        }
        return true;
    }

    match key.code {
        KeyCode::Char('h') => app.cursor = app.cursor.saturating_sub(1),
        KeyCode::Char('l') => app.cursor = (app.cursor + 1).min(app.input.chars().count()),
        KeyCode::Char('0') => app.cursor = logical_line_start(&app.input, app.cursor),
        KeyCode::Char('$') => app.cursor = logical_line_end(&app.input, app.cursor),
        KeyCode::Char('w') => app.move_word_right(),
        KeyCode::Char('b') => app.move_word_left(),
        KeyCode::Char('e') => app.move_word_end(),
        KeyCode::Char('i') => app.vim_mode = Some(VimMode::Insert),
        KeyCode::Char('a') => {
            if app.cursor < app.input.chars().count() {
                app.cursor += 1;
            }
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('I') => {
            app.cursor = logical_line_start(&app.input, app.cursor);
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('A') => {
            app.cursor = logical_line_end(&app.input, app.cursor);
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('o') => {
            app.cursor = logical_line_end(&app.input, app.cursor);
            app.insert_str("\n");
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('O') => {
            app.cursor = logical_line_start(&app.input, app.cursor);
            app.insert_str("\n");
            app.cursor = app.cursor.saturating_sub(1);
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('x') => {
            if app.cursor < app.input.chars().count() {
                app.delete_char();
            } else if app.cursor > 0 {
                app.cursor -= 1;
                app.backspace();
            }
        }
        KeyCode::Char('d') if key.modifiers.is_empty() => {
            app.vim_pending_op = Some('d');
        }
        KeyCode::Char('j') => {
            if !app.move_cursor_vertical(1) {
                app.scroll_down(1);
            }
        }
        KeyCode::Char('k') => {
            if !app.move_cursor_vertical(-1) {
                app.scroll_up(1);
            }
        }
        KeyCode::Char('G') => app.scroll_to_bottom(),
        KeyCode::Char('g') if key.modifiers.is_empty() => {
            app.vim_pending_op = Some('g');
        }
        KeyCode::Up => {
            if !app.move_cursor_vertical(-1) {
                app.scroll_up(1);
            }
        }
        KeyCode::Down => {
            if !app.move_cursor_vertical(1) {
                app.scroll_down(1);
            }
        }
        KeyCode::Left => app.cursor = app.cursor.saturating_sub(1),
        KeyCode::Right => app.cursor = (app.cursor + 1).min(app.input.chars().count()),
        KeyCode::Esc => {
            if app.input.is_empty() {
                if let Some(queued) = app.queued_messages.pop_back() {
                    app.cursor = queued.text.chars().count();
                    app.input = queued.text;
                    app.pending_images = queued.images;
                }
            }
        }
        _ => return false,
    }
    true
}
