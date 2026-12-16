use crossterm::event::{KeyCode, KeyEvent};

use crate::tui::state::{App, VimMode};

pub(super) fn handle_vim_normal_key(app: &mut App, key: KeyEvent) -> bool {
    let doubled = |c: char| key.code == KeyCode::Char(c) && key.modifiers.is_empty();
    match key.code {
        KeyCode::Char('h') => app.cursor = app.cursor.saturating_sub(1),
        KeyCode::Char('l') => app.cursor = (app.cursor + 1).min(app.input.chars().count()),
        KeyCode::Char('0') => app.cursor = 0,
        KeyCode::Char('$') => app.cursor = app.input.chars().count(),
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
            app.cursor = 0;
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('A') => {
            app.cursor = app.input.chars().count();
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('o') => {
            app.insert_str("\n");
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('O') => {
            app.insert_str("\n");
            app.cursor = 0;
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
        KeyCode::Char('d') if doubled('d') => app.delete_line(),
        KeyCode::Char('j') => {
            if !app.move_cursor_vertical(1) {
                app.scroll_up(1);
            }
        }
        KeyCode::Char('k') => {
            if !app.move_cursor_vertical(-1) {
                app.scroll_down(1);
            }
        }
        KeyCode::Char('G') => app.scroll_to_bottom(),
        KeyCode::Char('g') if doubled('g') => app.scroll_to_top(),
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
                    app.cursor = queued.chars().count();
                    app.input = queued;
                }
            }
        }
        _ => return false,
    }
    true
}
