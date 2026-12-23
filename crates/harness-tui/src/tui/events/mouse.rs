use crate::state::{MouseClick, UiState};

pub(super) fn classify_click(app: &mut UiState, col: u16, row: u16) -> MouseClick {
    let now = std::time::Instant::now();
    let is_double = app
        .last_click_at
        .is_some_and(|t| now.duration_since(t) < DOUBLE_CLICK_WINDOW)
        && app.last_mouse_down == Some((col, row));
    app.last_mouse_down = Some((col, row));
    app.last_click_at = Some(now);
    if is_double {
        app.last_mouse_down = None;
        MouseClick::Double
    } else {
        MouseClick::Single
    }
}

const DOUBLE_CLICK_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);
