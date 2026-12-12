use ratatui::layout::Rect;
use std::path::PathBuf;
use tokio::sync::oneshot;

use crate::agent::{ApprovalDecision, ExecutionMode};
use crate::config::ReasoningEffort;
use crate::llm::{Message, Usage};
use crate::session::{Session, SessionStore, SessionSummary, TranscriptItem};
use crate::theme::Theme;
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
    pub streaming_content: String,
    pub streaming_reasoning: String,
    pub input: String,
    pub cursor: usize,
    pub history: Vec<String>,
    pub history_idx: Option<usize>,
    pub scroll_state: ScrollState,
    pub max_scroll: u16,
    pub transcript_area: Rect,
    pub visible_cells: Vec<Vec<String>>,
    pub selection: Option<MouseSelection>,
    pub status: AgentStatus,
    pub spinner_tick: usize,
    pub pending_approval: Option<PendingApproval>,
    /// When a session has been flagged for renaming (from session selection view),
    /// stores its ID. The user types the new title into the input bar.
    pub rename_mode: Option<String>,
    pub session_selection: Option<SessionSelection>,
    pub active_goal: Option<ActiveGoal>,
    pub max_goal_iterations: usize,
    pub compact_tokens: u64,
    pub compact_message_count: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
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
            streaming_content: String::new(),
            streaming_reasoning: String::new(),
            input: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_idx: None,
            scroll_state: ScrollState::FollowBottom,
            max_scroll: 0,
            transcript_area: Rect::default(),
            visible_cells: Vec::new(),
            selection: None,
            status: AgentStatus::Idle,
            spinner_tick: 0,
            pending_approval: None,
            rename_mode: None,
            session_selection: None,
            active_goal: None,
            max_goal_iterations: 30,
            compact_tokens: 96_000,
            compact_message_count: 24,
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            should_quit: false,
        }
    }

    pub(super) fn flush_streaming(&mut self) {
        self.streaming_reasoning.clear();
        if !self.streaming_content.trim().is_empty() {
            let text = std::mem::take(&mut self.streaming_content);
            self.transcript.push(TranscriptItem::Assistant(text));
        } else {
            self.streaming_content.clear();
        }
    }

    pub fn apply_loaded_session(&mut self, session: Session) {
        self.prompt_tokens = session.usage.prompt_tokens;
        self.completion_tokens = session.usage.completion_tokens;
        self.total_tokens = session.usage.total_tokens;
        self.transcript = session.transcript.clone();
        self.transcript.push(TranscriptItem::System(format!(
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
    }

    pub(super) fn backspace(&mut self) {
        if self.cursor > 0 {
            let start = self.char_to_byte_index(self.cursor - 1);
            let end = self.char_to_byte_index(self.cursor);
            self.input.replace_range(start..end, "");
            self.cursor -= 1;
        }
    }

    pub(super) fn delete_char(&mut self) {
        let len = self.input.chars().count();
        if self.cursor < len {
            let start = self.char_to_byte_index(self.cursor);
            let end = self.char_to_byte_index(self.cursor + 1);
            self.input.replace_range(start..end, "");
        }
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
            } else {
                self.scroll_state = ScrollState::Manual(next);
            }
        }
    }

    #[cfg(test)]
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
            out_lines.push(line.trim_end().to_string());
        }
        out_lines.join("\n").trim_end().to_string()
    }
}
