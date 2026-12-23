use crossterm::event::{KeyCode, KeyEvent};

use super::reduce_cursor_edit;
use crate::state::{UiState, VimMode};

enum VimMotion {
    WordEnd,
    LineStart,
    LineEnd,
}

fn reduce_vim_motion(app: &mut UiState, motion: VimMotion) {
    let mut state = crate::state::InputState::from_app(app);
    match motion {
        VimMotion::WordEnd => state.move_word_end(),
        VimMotion::LineStart => state.move_logical_line_start(),
        VimMotion::LineEnd => state.move_logical_line_end(),
    }
    state.apply_to(app);
}

fn reduce_vim_line_delete(app: &mut UiState) {
    let mut state = crate::state::InputState::from_app(app);
    state.delete_logical_line();
    state.apply_to(app);
    app.slash_selected = 0;
    app.mention_selected = 0;
    app.mention_dismissed = false;
}

pub(super) fn handle_vim_normal_key(app: &mut UiState, key: KeyEvent) -> bool {
    if let Some(pending) = app.vim_pending_op.take() {
        if key.modifiers.is_empty() {
            match (pending, key.code) {
                ('d', KeyCode::Char('d')) => {
                    reduce_vim_line_delete(app);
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
        KeyCode::Char('h') => {
            reduce_cursor_edit(
                app,
                KeyEvent::new(KeyCode::Left, crossterm::event::KeyModifiers::NONE),
            );
        }
        KeyCode::Char('l') => {
            reduce_cursor_edit(
                app,
                KeyEvent::new(KeyCode::Right, crossterm::event::KeyModifiers::NONE),
            );
        }
        KeyCode::Char('0') => reduce_vim_motion(app, VimMotion::LineStart),
        KeyCode::Char('$') => reduce_vim_motion(app, VimMotion::LineEnd),
        KeyCode::Char('w') => {
            reduce_cursor_edit(
                app,
                KeyEvent::new(KeyCode::Char('f'), crossterm::event::KeyModifiers::ALT),
            );
        }
        KeyCode::Char('b') => {
            reduce_cursor_edit(
                app,
                KeyEvent::new(KeyCode::Char('b'), crossterm::event::KeyModifiers::ALT),
            );
        }
        KeyCode::Char('e') => reduce_vim_motion(app, VimMotion::WordEnd),
        KeyCode::Char('i') => app.vim_mode = Some(VimMode::Insert),
        KeyCode::Char('a') => {
            if app.cursor < app.input.chars().count() {
                app.cursor += 1;
            }
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('I') => {
            reduce_vim_motion(app, VimMotion::LineStart);
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('A') => {
            reduce_vim_motion(app, VimMotion::LineEnd);
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('o') => {
            reduce_vim_motion(app, VimMotion::LineEnd);
            app.insert_str("\n");
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('O') => {
            reduce_vim_motion(app, VimMotion::LineStart);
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
        KeyCode::Left => {
            reduce_cursor_edit(app, key);
        }
        KeyCode::Right => {
            reduce_cursor_edit(app, key);
        }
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
