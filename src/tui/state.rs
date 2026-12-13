use ratatui::layout::Rect;
use ratatui::text::Line;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Instant;
use tokio::sync::oneshot;

use crate::agent::{ApprovalDecision, ExecutionMode};
use crate::config::ReasoningEffort;
use crate::llm::{Message, Usage};
use crate::session::{unix_now, Session, SessionStore, SessionSummary, TranscriptItem};
use crate::theme::{Palette, Theme};
use crate::tool::ToolKind;

#[derive(Debug, Clone)]
pub enum AgentStatus {
    Idle,
    Thinking,
    Streaming,
    AwaitingApproval,
    Executing(ToolKind, String),
}

#[derive(Debug, Clone)]
pub struct ActiveGoal {
    pub objective: String,
    pub iteration: usize,
    pub max_iterations: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseSelection {
    pub anchor: (u16, u16),
    pub focus: (u16, u16),
}

impl MouseSelection {
    /// Returns normalized `(start, end)` ordered top-to-bottom, left-to-right.
    pub fn normalized(&self) -> ((u16, u16), (u16, u16)) {
        if (self.anchor.1, self.anchor.0) <= (self.focus.1, self.focus.0) {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    pub fn contains(&self, col: u16, row: u16) -> bool {
        let ((sc, sr), (ec, er)) = self.normalized();
        if row < sr || row > er {
            return false;
        }
        if sr == er {
            col >= sc && col <= ec
        } else if row == sr {
            col >= sc
        } else if row == er {
            col <= ec
        } else {
            true
        }
    }
}

#[derive(Debug)]
pub struct PendingApproval {
    pub kind: ToolKind,
    pub command: String,
    pub timeout_secs: u64,
    pub warning: Option<String>,
    pub reply: oneshot::Sender<ApprovalDecision>,
}

/// Interactive session list for `/resume`.
pub struct SessionSelection {
    pub sessions: Vec<SessionSummary>,
    pub selected_index: usize,
    pub current_session_id: String,
}

impl SessionSelection {
    pub fn new(sessions: Vec<SessionSummary>, current_session_id: String) -> Self {
        Self {
            sessions,
            selected_index: 0,
            current_session_id,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollState {
    /// Pinned to the bottom of the transcript as new content arrives.
    FollowBottom,
    /// User manually scrolled to a specific line offset from the top.
    Manual(u16),
}

#[derive(Debug, Default)]
pub struct TranscriptCache {
    pub width: u16,
    pub expand_details: bool,
    pub palette: Option<Palette>,
    pub rendered_count: usize,
    pub first_item: Option<TranscriptItem>,
    pub last_item: Option<TranscriptItem>,
    pub lines: Vec<Line<'static>>,
    /// Prefix sums of wrapped visual row counts for `lines` (`len == lines.len() + 1`, starts at 0).
    pub prefix_heights: Vec<usize>,
    pub streaming_width: u16,
    pub streaming_palette: Option<Palette>,
    pub streaming_reasoning: String,
    pub streaming_content: String,
    pub streaming_lines: Vec<Line<'static>>,
    /// Prefix sums of wrapped visual row counts for `streaming_lines`.
    pub streaming_prefix_heights: Vec<usize>,
    #[cfg(test)]
    pub items_rendered: usize,
    #[cfg(test)]
    pub streaming_renders: usize,
}

impl TranscriptCache {
    pub fn reset_committed(&mut self, width: u16, expand_details: bool, palette: Palette) {
        self.width = width;
        self.expand_details = expand_details;
        self.palette = Some(palette);
        self.rendered_count = 0;
        self.first_item = None;
        self.last_item = None;
        self.lines.clear();
        self.prefix_heights.clear();
        self.prefix_heights.push(0);
    }

    pub fn clear_streaming(&mut self, width: u16, palette: Palette) {
        self.streaming_width = width;
        self.streaming_palette = Some(palette);
        self.streaming_reasoning.clear();
        self.streaming_content.clear();
        self.streaming_lines.clear();
        self.streaming_prefix_heights.clear();
        self.streaming_prefix_heights.push(0);
    }
}

pub struct App {
    pub model: String,
    pub workdir: PathBuf,
    pub workdir_display: String,
    pub is_mlx: bool,
    pub theme: Theme,
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Current execution mode (Auto, Confirm, or Plan).
    pub mode: ExecutionMode,
    /// Mode saved before entering Plan Mode (Auto or Confirm).
    pub pre_plan_mode: ExecutionMode,
    pub session: Session,
    pub session_store: Option<SessionStore>,
    pub session_dirty: bool,
    pub transcript: Vec<TranscriptItem>,
    pub transcript_timestamps: Vec<u64>,
    pub streaming_content: String,
    pub streaming_reasoning: String,
    pub input: String,
    pub cursor: usize,
    pub history: Vec<String>,
    pub history_idx: Option<usize>,
    pub scroll_state: ScrollState,
    pub max_scroll: u16,
    pub transcript_viewport_height: u16,
    pub unread_below: bool,
    pub transcript_area: Rect,
    pub transcript_cache: TranscriptCache,
    pub visible_cells: Vec<Vec<String>>,
    pub selection: Option<MouseSelection>,
    pub expand_details: bool,
    pub queued_messages: VecDeque<String>,
    pub slash_selected: usize,
    pub status: AgentStatus,
    pub status_started_at: Option<Instant>,
    pub reasoning_started_at: Option<Instant>,
    pub tool_started_at: Option<Instant>,
    pub spinner_tick: usize,
    pub pending_approval: Option<PendingApproval>,
    /// When a session has been flagged for renaming (from session selection view),
    /// stores its ID. The user types the new title into the input bar.
    pub rename_mode: Option<String>,
    pub session_selection: Option<SessionSelection>,
    pub session_sidebar: Option<SessionSelection>,
    pub active_goal: Option<ActiveGoal>,
    pub max_goal_iterations: usize,
    pub compact_tokens: u64,
    pub compact_message_count: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub system_prompt_tokens: u64,
    pub system_prompt_text: String,
    pub show_system_prompt_modal: bool,
    pub should_quit: bool,
}

impl App {
    pub fn new(
        model: String,
        workdir_display: String,
        is_mlx: bool,
        mode: ExecutionMode,
        theme: Theme,
    ) -> Self {
        let mode_label = match mode {
            ExecutionMode::Auto => "AUTO-APPROVE (Ctrl+A or /auto to switch to confirmation mode)",
            ExecutionMode::Confirm => "CONFIRM (Ctrl+A or /auto to switch to auto-approve)",
            ExecutionMode::Plan => "PLAN (Shift+Tab or /plan off to exit)",
        };
        let backend_hint = if is_mlx {
            format!("Backend: Local MLX ({model})")
        } else {
            format!("Model: {model}")
        };
        let welcome = format!(
            "Welcome to Harness — `bash` for files & processes, `execute_code` (stateful Python) for everything else.\n\
             {backend_hint} | Mode: {mode_label}\n\
             Type a message and press Enter, or /help for commands."
        );
        let workdir = PathBuf::from(&workdir_display);
        let session = Session::new(model.clone(), workdir.clone());
        Self {
            model,
            workdir,
            workdir_display,
            is_mlx,
            theme,
            reasoning_effort: None,
            mode,
            pre_plan_mode: mode,
            session,
            session_store: None,
            session_dirty: false,
            transcript: vec![TranscriptItem::System(welcome)],
            transcript_timestamps: vec![unix_now()],
            streaming_content: String::new(),
            streaming_reasoning: String::new(),
            input: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_idx: None,
            scroll_state: ScrollState::FollowBottom,
            max_scroll: 0,
            transcript_viewport_height: 0,
            unread_below: false,
            transcript_area: Rect::default(),
            transcript_cache: TranscriptCache::default(),
            visible_cells: Vec::new(),
            selection: None,
            expand_details: false,
            queued_messages: VecDeque::new(),
            slash_selected: 0,
            status: AgentStatus::Idle,
            status_started_at: None,
            reasoning_started_at: None,
            tool_started_at: None,
            spinner_tick: 0,
            pending_approval: None,
            rename_mode: None,
            session_selection: None,
            session_sidebar: None,
            active_goal: None,
            max_goal_iterations: 30,
            compact_tokens: 96_000,
            compact_message_count: 24,
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            system_prompt_tokens: 0,
            system_prompt_text: String::new(),
            show_system_prompt_modal: false,
            should_quit: false,
        }
    }

    pub(super) fn set_status(&mut self, next: AgentStatus) {
        let is_active = matches!(
            next,
            AgentStatus::Thinking | AgentStatus::Streaming | AgentStatus::Executing(_, _)
        );
        let same_phase = std::mem::discriminant(&self.status) == std::mem::discriminant(&next);
        if is_active {
            if !same_phase || self.status_started_at.is_none() {
                self.status_started_at = Some(Instant::now());
            }
        } else {
            self.status_started_at = None;
        }
        self.status = next;
    }

    pub(super) fn mark_unread_if_manual(&mut self) {
        if matches!(self.scroll_state, ScrollState::Manual(_)) {
            self.unread_below = true;
        }
    }

    pub(super) fn push_transcript(&mut self, item: TranscriptItem) {
        self.transcript.push(item);
        while self.transcript_timestamps.len() + 1 < self.transcript.len() {
            self.transcript_timestamps.push(0);
        }
        self.transcript_timestamps.push(unix_now());
    }

    pub(super) fn toggle_session_sidebar(&mut self) {
        if self.session_sidebar.is_some() {
            self.session_sidebar = None;
            return;
        }
        let Some(ref store) = self.session_store else {
            self.push_transcript(TranscriptItem::Error(
                "Session storage is unavailable.".to_string(),
            ));
            self.scroll_to_bottom();
            return;
        };
        match store.list() {
            Ok(mut list) => {
                list.truncate(10);
                self.session_sidebar = Some(SessionSelection::new(list, self.session.id.clone()));
            }
            Err(err) => {
                self.push_transcript(TranscriptItem::Error(format!("{err:#}")));
                self.scroll_to_bottom();
            }
        }
    }

    pub(super) fn flush_streaming(&mut self) {
        let reasoning_ms = self
            .reasoning_started_at
            .take()
            .map(|t| t.elapsed().as_millis() as u64);
        if !self.streaming_reasoning.trim().is_empty() {
            let text = std::mem::take(&mut self.streaming_reasoning);
            self.push_transcript(TranscriptItem::Reasoning {
                text,
                duration_ms: reasoning_ms,
            });
            self.mark_unread_if_manual();
        } else {
            self.streaming_reasoning.clear();
        }
        if !self.streaming_content.trim().is_empty() {
            let text = std::mem::take(&mut self.streaming_content);
            self.push_transcript(TranscriptItem::Assistant(text));
            self.mark_unread_if_manual();
        } else {
            self.streaming_content.clear();
        }
    }

    pub fn apply_loaded_session(&mut self, session: Session) {
        self.prompt_tokens = session.usage.prompt_tokens;
        self.completion_tokens = session.usage.completion_tokens;
        self.total_tokens = session.usage.total_tokens;
        self.transcript = session.transcript.clone();
        self.transcript_timestamps = session.transcript_timestamps.clone();
        self.push_transcript(TranscriptItem::System(format!(
            "Resumed session {} — \"{}\"",
            session.id, session.title
        )));
        self.session = session;
        self.session_dirty = true;
        self.scroll_to_bottom();
    }

    /// Toggles Plan Mode: if in Plan, exit it; otherwise enter Plan.
    pub fn toggle_plan_mode(&mut self) {
        if self.mode == ExecutionMode::Plan {
            self.exit_plan_mode();
        } else {
            self.enter_plan_mode();
        }
        self.scroll_to_bottom();
    }

    /// Enters Plan Mode, saving the current mode as `pre_plan_mode`.
    pub fn enter_plan_mode(&mut self) {
        if self.mode != ExecutionMode::Plan {
            self.pre_plan_mode = self.mode;
        }
        self.mode = ExecutionMode::Plan;
        self.transcript.push(TranscriptItem::System(
            "Entered Plan Mode (read-only). Use read-only bash commands (rg, cat, ls, git, etc.) to inspect the codebase. /execute to implement, Shift+Tab to exit.".to_string(),
        ));
    }

    /// Exits Plan Mode, restoring the saved `pre_plan_mode`.
    pub fn exit_plan_mode(&mut self) {
        let restored = self.pre_plan_mode;
        self.mode = restored;
        let mode_label = match restored {
            ExecutionMode::Auto => {
                "Auto-approve ENABLED (commands will execute without prompting)."
            }
            ExecutionMode::Confirm => {
                "Auto-approve DISABLED (you will be prompted before each command)."
            }
            ExecutionMode::Plan => unreachable!(),
        };
        self.transcript.push(TranscriptItem::System(format!(
            "Exited Plan Mode — restored {mode_label}"
        )));
    }

    pub(super) fn persist_session(&mut self, messages: Vec<Message>) {
        if !self.session_dirty {
            return;
        }
        let Some(ref store) = self.session_store else {
            return;
        };
        self.session.messages = messages;
        self.session.transcript = self.transcript.clone();
        self.session.transcript_timestamps = self.transcript_timestamps.clone();
        self.session.usage = Usage {
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
            total_tokens: self.total_tokens,
        };
        if let Err(err) = store.save(&mut self.session) {
            self.transcript.push(TranscriptItem::Error(format!(
                "Failed to save session: {err:#}"
            )));
        }
    }

    pub(super) fn toggle_auto_approve(&mut self) {
        match self.mode {
            ExecutionMode::Plan => {
                self.exit_plan_mode();
            }
            ExecutionMode::Auto => {
                self.mode = ExecutionMode::Confirm;
            }
            ExecutionMode::Confirm => {
                self.mode = ExecutionMode::Auto;
            }
        }
        let label = match self.mode {
            ExecutionMode::Auto => {
                "Auto-approve ENABLED (commands will execute without prompting)."
            }
            ExecutionMode::Confirm => {
                "Auto-approve DISABLED (you will be prompted before each command)."
            }
            ExecutionMode::Plan => unreachable!(),
        };
        self.transcript
            .push(TranscriptItem::System(label.to_string()));
        self.scroll_to_bottom();
    }

    pub(super) fn insert_char(&mut self, c: char) {
        let byte_idx = self.char_to_byte_index(self.cursor);
        self.input.insert(byte_idx, c);
        self.cursor += 1;
        self.slash_selected = 0;
    }

    pub(super) fn insert_str(&mut self, s: &str) {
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
    }

    pub(super) fn backspace(&mut self) {
        if self.cursor > 0 {
            let start = self.char_to_byte_index(self.cursor - 1);
            let end = self.char_to_byte_index(self.cursor);
            self.input.replace_range(start..end, "");
            self.cursor -= 1;
            self.slash_selected = 0;
        }
    }

    pub(super) fn delete_char(&mut self) {
        let len = self.input.chars().count();
        if self.cursor < len {
            let start = self.char_to_byte_index(self.cursor);
            let end = self.char_to_byte_index(self.cursor + 1);
            self.input.replace_range(start..end, "");
            self.slash_selected = 0;
        }
    }

    pub(super) fn delete_word_back(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let chars: Vec<char> = self.input.chars().collect();
        let mut new_cursor = self.cursor.min(chars.len());
        while new_cursor > 0 && chars[new_cursor - 1].is_whitespace() {
            new_cursor -= 1;
        }
        while new_cursor > 0 && !chars[new_cursor - 1].is_whitespace() {
            new_cursor -= 1;
        }
        let start = self.char_to_byte_index(new_cursor);
        let end = self.char_to_byte_index(self.cursor);
        self.input.replace_range(start..end, "");
        self.cursor = new_cursor;
        self.slash_selected = 0;
    }

    pub(super) fn kill_to_start(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let end = self.char_to_byte_index(self.cursor);
        self.input.replace_range(0..end, "");
        self.cursor = 0;
        self.slash_selected = 0;
    }

    pub(super) fn kill_to_end(&mut self) {
        let start = self.char_to_byte_index(self.cursor);
        if start < self.input.len() {
            self.input.truncate(start);
            self.slash_selected = 0;
        }
    }

    pub(super) fn move_word_left(&mut self) {
        let chars: Vec<char> = self.input.chars().collect();
        let mut pos = self.cursor.min(chars.len());
        while pos > 0 && chars[pos - 1].is_whitespace() {
            pos -= 1;
        }
        while pos > 0 && !chars[pos - 1].is_whitespace() {
            pos -= 1;
        }
        self.cursor = pos;
    }

    pub(super) fn move_word_right(&mut self) {
        let chars: Vec<char> = self.input.chars().collect();
        let len = chars.len();
        let mut pos = self.cursor.min(len);
        while pos < len && chars[pos].is_whitespace() {
            pos += 1;
        }
        while pos < len && !chars[pos].is_whitespace() {
            pos += 1;
        }
        self.cursor = pos;
    }

    fn char_to_byte_index(&self, char_idx: usize) -> usize {
        self.input
            .char_indices()
            .nth(char_idx)
            .map(|(i, _)| i)
            .unwrap_or(self.input.len())
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll_state = ScrollState::FollowBottom;
        self.unread_below = false;
    }

    pub(super) fn scroll_to_top(&mut self) {
        self.selection = None;
        if self.max_scroll > 0 {
            self.scroll_state = ScrollState::Manual(0);
        }
    }

    pub(super) fn half_page_lines(&self) -> u16 {
        (self.transcript_viewport_height / 2).max(5)
    }

    pub(super) fn scroll_up(&mut self, lines: u16) {
        self.selection = None;
        if self.max_scroll == 0 {
            return;
        }
        let current = match self.scroll_state {
            ScrollState::FollowBottom => self.max_scroll,
            ScrollState::Manual(offset) => offset.min(self.max_scroll),
        };
        self.scroll_state = ScrollState::Manual(current.saturating_sub(lines));
    }

    pub(super) fn scroll_down(&mut self, lines: u16) {
        self.selection = None;
        if let ScrollState::Manual(offset) = self.scroll_state {
            let next = offset.saturating_add(lines).min(self.max_scroll);
            if next >= self.max_scroll {
                self.scroll_state = ScrollState::FollowBottom;
                self.unread_below = false;
            } else {
                self.scroll_state = ScrollState::Manual(next);
            }
        }
    }

    pub fn extract_selection_text(&self, sel: MouseSelection) -> String {
        let a = self.transcript_area;
        if a.width == 0 || a.height == 0 || self.visible_cells.is_empty() {
            return String::new();
        }
        let ((sc, sr), (ec, er)) = sel.normalized();
        let max_row_idx = self.visible_cells.len().saturating_sub(1);
        let start_row = sr.saturating_sub(a.y) as usize;
        let end_row = (er.saturating_sub(a.y) as usize).min(max_row_idx);
        if start_row > end_row {
            return String::new();
        }

        let mut out_lines = Vec::new();
        for (row_idx, row_cells) in self
            .visible_cells
            .iter()
            .enumerate()
            .take(end_row + 1)
            .skip(start_row)
        {
            if row_cells.is_empty() {
                out_lines.push(String::new());
                continue;
            }
            let c_start = if row_idx == start_row {
                (sc.saturating_sub(a.x) as usize).min(row_cells.len().saturating_sub(1))
            } else {
                0
            };
            let c_end = if row_idx == end_row {
                (ec.saturating_sub(a.x) as usize).min(row_cells.len().saturating_sub(1))
            } else {
                row_cells.len().saturating_sub(1)
            };
            if c_start > c_end {
                out_lines.push(String::new());
                continue;
            }
            let mut line = String::new();
            for sym in &row_cells[c_start..=c_end] {
                line.push_str(sym);
            }
            let trimmed = line.trim_end();
            let cleaned = if c_start == 0 {
                strip_transcript_gutter(trimmed)
            } else {
                trimmed
            };
            out_lines.push(cleaned.to_string());
        }
        out_lines.join("\n").trim_end().to_string()
    }
}

/// Strips transcript rendering gutters (`  │ `, `│ `) from full-line selections so copied
/// code blocks and tool outputs paste cleanly.
fn strip_transcript_gutter(line: &str) -> &str {
    if let Some(rest) = line.strip_prefix("  │ ") {
        rest
    } else if let Some(rest) = line.strip_prefix("│ ") {
        rest
    } else {
        line
    }
}
