mod input;
#[cfg(test)]
mod mention_tests;
mod selection;

pub use selection::*;

#[cfg(test)]
pub use super::mention::{candidates_for, find_mention};

use ratatui::layout::Rect;
use ratatui::text::Line;
use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

use crate::agent::{ApprovalDecision, ExecutionMode, SharedExecutionMode};
use crate::config::ReasoningEffort;
use crate::llm::{Message, Usage};
use crate::markdown::IconMode;
use crate::model_limits::{resolve_default_budgets, ContextWindowSource, ModelBudgets};
use crate::prefs::PrefsStore;
use crate::session::{
    unix_now, Session, SessionStore, SessionSummary, TitleSource, TranscriptItem,
};
use crate::theme::{Palette, Theme};
use crate::tool::ToolRoute;
use std::num::NonZeroUsize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VimMode {
    Normal,
    Insert,
}

#[derive(Debug, Clone)]
pub enum AgentStatus {
    Idle,
    Thinking,
    Streaming,
    AwaitingApproval,
    Executing(ToolRoute, String),
}

#[derive(Debug, Clone)]
pub struct ActiveGoal {
    pub objective: String,
    pub iteration: usize,
    pub max_iterations: Option<NonZeroUsize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseSelection {
    pub anchor: (u16, u16),
    pub focus: (u16, u16),
}

impl MouseSelection {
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
    pub kind: ToolRoute,
    pub command: String,
    pub timeout_secs: u64,
    pub warning: Option<String>,
    pub background: Option<u64>,
    pub reply: oneshot::Sender<ApprovalDecision>,
}

#[derive(Debug)]
pub struct PendingMcpAuth {
    pub server_name: String,
    pub paste_tx: Option<oneshot::Sender<String>>,
    pub cancel_tx: Option<oneshot::Sender<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Success,
    Warning,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub message: String,
    pub level: ToastLevel,
    pub expires_at: Instant,
}

#[derive(Debug, Default, Clone)]
pub struct SearchState {
    pub active: bool,
    pub query: String,
    pub match_rows: Vec<usize>,
    pub current_match: usize,
    pub last_query: String,
    pub last_cache_gen: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollState {
    FollowBottom,
    Manual(usize),
}

#[derive(Debug, Default)]
pub struct TranscriptCache {
    pub generation: u64,
    pub width: u16,
    pub expand_details: bool,
    pub expanded_overrides: BTreeSet<usize>,
    pub palette: Option<Palette>,
    pub icon_mode: Option<IconMode>,
    pub rendered_count: usize,
    pub first_item: Option<TranscriptItem>,
    pub last_item: Option<TranscriptItem>,
    pub lines: Vec<Line<'static>>,
    pub prefix_heights: Vec<usize>,
    pub line_items: Vec<(usize, usize)>,
    pub collapsible_rows: Vec<(usize, usize)>,
    pub streaming_width: u16,
    pub streaming_palette: Option<Palette>,
    pub streaming_icon_mode: Option<IconMode>,
    pub streaming_reasoning: String,
    pub streaming_content: String,
    pub streaming_lines: Vec<Line<'static>>,
    pub streaming_prefix_heights: Vec<usize>,
    #[cfg(test)]
    pub items_rendered: usize,
    #[cfg(test)]
    pub streaming_renders: usize,
}

impl TranscriptCache {
    pub fn reset_committed(
        &mut self,
        width: u16,
        expand_details: bool,
        expanded_overrides: &BTreeSet<usize>,
        palette: Palette,
        icon_mode: IconMode,
    ) {
        self.generation = self.generation.wrapping_add(1);
        self.width = width;
        self.expand_details = expand_details;
        self.expanded_overrides = expanded_overrides.clone();
        self.palette = Some(palette);
        self.icon_mode = Some(icon_mode);
        self.rendered_count = 0;
        self.first_item = None;
        self.last_item = None;
        self.lines.clear();
        self.prefix_heights.clear();
        self.prefix_heights.push(0);
        self.line_items.clear();
        self.collapsible_rows.clear();
    }

    pub fn clear_streaming(&mut self, width: u16, palette: Palette, icon_mode: IconMode) {
        self.streaming_width = width;
        self.streaming_palette = Some(palette);
        self.streaming_icon_mode = Some(icon_mode);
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
    pub snapshots: Option<crate::snapshots::SnapshotStore>,
    pub git_branch: Option<String>,
    pub is_mlx: bool,
    pub theme: Theme,
    pub icon_mode: IconMode,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub mode: ExecutionMode,
    pub shared_mode: SharedExecutionMode,
    pub pre_plan_mode: ExecutionMode,
    pub debug_mode: bool,
    pub session: Session,
    pub session_store: Option<SessionStore>,
    pub agent_snapshot: Option<Arc<RwLock<Arc<Vec<Message>>>>>,
    pub recent_sessions: Vec<SessionSummary>,
    pub prefs_store: Option<PrefsStore>,
    pub base_url: String,
    pub session_dirty: bool,
    pub session_persisted: bool,
    pub title_generating: bool,
    pub transcript: Vec<TranscriptItem>,
    pub transcript_timestamps: Vec<u64>,
    pub streaming_content: String,
    pub streaming_reasoning: String,
    pub input: String,
    pub cursor: usize,
    pub history: Vec<String>,
    pub history_idx: Option<usize>,
    pub scroll_state: ScrollState,
    pub max_scroll: usize,
    pub transcript_viewport_height: u16,
    pub unread_below: bool,
    pub transcript_area: Rect,
    pub transcript_cache: TranscriptCache,
    pub transcript_row_map: Vec<Option<(usize, usize)>>,
    pub visible_cells: Vec<Vec<String>>,
    pub selection: Option<MouseSelection>,
    pub last_mouse_down: Option<(u16, u16)>,
    pub last_click_at: Option<Instant>,
    pub expand_details: bool,
    pub expanded_items: BTreeSet<usize>,
    pub queued_messages: VecDeque<String>,
    pub jobs_dir: Option<PathBuf>,
    pub mcp: Option<Arc<crate::mcp::McpManager>>,
    pub pending_mcp_auth: Option<PendingMcpAuth>,
    pub active_jobs: usize,
    pub slash_selected: usize,
    pub mention_selected: usize,
    pub mention_cache: Option<(String, Vec<PathBuf>)>,
    pub status: AgentStatus,
    pub status_started_at: Option<Instant>,
    pub reasoning_started_at: Option<Instant>,
    pub tool_started_at: Option<Instant>,
    pub live_tool_output: VecDeque<String>,
    pub live_tool_partial: String,
    pub spinner_tick: usize,
    pub pending_approval: Option<PendingApproval>,
    pub approval_scroll: u16,
    pub rename_mode: Option<String>,
    pub session_selection: Option<SessionSelection>,
    pub session_sidebar: Option<SessionSelection>,
    pub model_selection: Option<ModelSelection>,
    pub effort_selection: Option<EffortSelection>,
    pub turn_count: usize,
    pub vim_mode: Option<VimMode>,
    pub active_goal: Option<ActiveGoal>,
    pub max_goal_iterations: Option<NonZeroUsize>,
    pub context_window: u64,
    pub context_source: ContextWindowSource,
    pub compact_tokens: u64,
    pub max_output_bytes: usize,
    pub compact_message_count: usize,
    pub context_tokens: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub session_cost: f64,
    pub notify_mode: crate::prefs::NotifyMode,
    pub turn_started_at: Option<std::time::Instant>,
    pub system_prompt_tokens: u64,
    pub system_prompt_text: String,
    pub show_system_prompt_modal: bool,
    pub system_prompt_scroll: u16,
    pub toast: Option<Toast>,
    pub search: SearchState,
    pub last_input_width: usize,
    pub jump_pill_area: Option<Rect>,
    pub sidebar_area: Option<Rect>,
    pub sidebar_item_rects: Vec<(Rect, usize)>,
    pub collapsible_header_rows: Vec<(u16, usize)>,
    pub skill_selection: Option<SkillSelection>,
    pub should_quit: bool,
    pub upgrade_pending: bool,
    pub upgrade_selection: Option<UpgradeSelection>,
    pub upgrade_rx:
        Option<tokio::sync::oneshot::Receiver<anyhow::Result<crate::upgrade::UpgradeOutcome>>>,
}

impl App {
    pub fn new(
        model: String,
        workdir_display: String,
        is_mlx: bool,
        mode: ExecutionMode,
        theme: Theme,
    ) -> Self {
        let workdir = PathBuf::from(&workdir_display);
        let snapshots = crate::snapshots::SnapshotStore::for_workdir(&workdir);
        let git_branch = detect_git_branch(&workdir);
        let session = Session::new(model.clone(), workdir.clone());
        let pre_plan_mode = if mode == ExecutionMode::Plan {
            ExecutionMode::Confirm
        } else {
            mode
        };
        let budgets = resolve_default_budgets(&model, is_mlx);
        Self {
            model,
            workdir,
            workdir_display,
            snapshots,
            git_branch,
            is_mlx,
            theme,
            icon_mode: IconMode::default(),
            reasoning_effort: None,
            mode,
            shared_mode: SharedExecutionMode::new(mode),
            pre_plan_mode,
            debug_mode: false,
            session,
            session_store: None,
            agent_snapshot: None,
            recent_sessions: Vec::new(),
            prefs_store: None,
            base_url: String::new(),
            session_dirty: false,
            session_persisted: false,
            title_generating: false,
            transcript: Vec::new(),
            transcript_timestamps: Vec::new(),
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
            transcript_row_map: Vec::new(),
            visible_cells: Vec::new(),
            selection: None,
            last_mouse_down: None,
            last_click_at: None,
            expand_details: false,
            expanded_items: BTreeSet::new(),
            queued_messages: VecDeque::new(),
            jobs_dir: None,
            mcp: None,
            pending_mcp_auth: None,
            active_jobs: 0,
            slash_selected: 0,
            mention_selected: 0,
            mention_cache: None,
            status: AgentStatus::Idle,
            status_started_at: None,
            reasoning_started_at: None,
            tool_started_at: None,
            live_tool_output: VecDeque::new(),
            live_tool_partial: String::new(),
            spinner_tick: 0,
            pending_approval: None,
            approval_scroll: 0,
            rename_mode: None,
            session_selection: None,
            session_sidebar: None,
            model_selection: None,
            effort_selection: None,
            turn_count: 0,
            vim_mode: None,
            active_goal: None,
            max_goal_iterations: NonZeroUsize::new(30),
            context_window: budgets.context_window,
            context_source: budgets.source,
            compact_tokens: budgets.compact_tokens,
            max_output_bytes: budgets.max_output_bytes,
            compact_message_count: 24,
            context_tokens: 0,
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            session_cost: 0.0,
            notify_mode: crate::prefs::NotifyMode::default(),
            turn_started_at: None,
            system_prompt_tokens: 0,
            system_prompt_text: String::new(),
            show_system_prompt_modal: false,
            system_prompt_scroll: 0,
            toast: None,
            search: SearchState::default(),
            last_input_width: 80,
            jump_pill_area: None,
            sidebar_area: None,
            sidebar_item_rects: Vec::new(),
            collapsible_header_rows: Vec::new(),
            should_quit: false,
            upgrade_pending: false,
            skill_selection: None,
            upgrade_selection: None,
            upgrade_rx: None,
        }
    }

    pub fn show_toast(&mut self, message: impl Into<String>, level: ToastLevel) {
        self.toast = Some(Toast {
            message: message.into(),
            level,
            expires_at: Instant::now() + Duration::from_secs(3),
        });
    }

    pub fn expire_toast(&mut self) -> bool {
        if let Some(ref toast) = self.toast {
            if Instant::now() >= toast.expires_at {
                self.toast = None;
                return true;
            }
        }
        false
    }

    pub fn toggle_item_expanded(&mut self, idx: usize) {
        if !self.expanded_items.remove(&idx) {
            self.expanded_items.insert(idx);
        }
    }

    pub fn push_live_tool_chunk(&mut self, chunk: &str) {
        const MAX_LIVE_LINES: usize = 5;
        for ch in chunk.chars() {
            if ch == '\n' {
                let line = std::mem::take(&mut self.live_tool_partial);
                let trimmed = line.trim_end_matches('\r');
                if !trimmed.trim().is_empty() {
                    if self.live_tool_output.len() >= MAX_LIVE_LINES {
                        self.live_tool_output.pop_front();
                    }
                    self.live_tool_output.push_back(trimmed.to_string());
                }
            } else {
                self.live_tool_partial.push(ch);
            }
        }
    }

    pub fn clear_live_tool_output(&mut self) {
        self.live_tool_output.clear();
        self.live_tool_partial.clear();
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

    pub async fn mcp_reports(&self) -> Vec<crate::mcp::McpServerReport> {
        match &self.mcp {
            Some(mgr) => mgr.server_details().await,
            None => Vec::new(),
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

    pub fn apply_budgets(&mut self, budgets: ModelBudgets) {
        self.context_window = budgets.context_window;
        self.context_source = budgets.source;
        self.compact_tokens = budgets.compact_tokens;
        self.max_output_bytes = budgets.max_output_bytes;
    }

    pub fn active_context_tokens(&self) -> u64 {
        if self.context_tokens > 0 {
            self.context_tokens
        } else {
            self.total_tokens
        }
    }

    pub fn apply_loaded_session(&mut self, session: Session) {
        self.prompt_tokens = session.usage.prompt_tokens;
        self.completion_tokens = session.usage.completion_tokens;
        self.total_tokens = session.usage.total_tokens;
        self.session_cost = session.session_cost;
        self.context_tokens = 0;
        self.transcript = session.transcript.clone();
        self.transcript_timestamps = session.transcript_timestamps.clone();
        self.turn_count = self
            .transcript
            .iter()
            .filter(|item| matches!(item, TranscriptItem::User(_)))
            .count();
        self.expanded_items.clear();
        let label = format!("Resumed #{} — {}", session.id, session.title);
        self.session = session;
        self.session_dirty = true;
        self.session_persisted = true;
        self.show_toast(label, ToastLevel::Info);
        self.scroll_to_bottom();
    }

    pub fn toggle_plan_mode(&mut self) {
        if self.mode == ExecutionMode::Plan {
            self.exit_plan_mode();
        } else {
            self.enter_plan_mode();
        }
    }

    pub fn has_blocking_modal(&self) -> bool {
        self.pending_approval.is_some()
            || self.show_system_prompt_modal
            || self.effort_selection.is_some()
            || self.model_selection.is_some()
            || self.session_selection.is_some()
            || self.upgrade_selection.is_some()
            || self.skill_selection.is_some()
    }

    pub(crate) fn rect_contains(r: Rect, col: u16, row: u16) -> bool {
        col >= r.x
            && col < r.x.saturating_add(r.width)
            && row >= r.y
            && row < r.y.saturating_add(r.height)
    }

    pub fn refresh_recent_sessions(&mut self) {
        self.recent_sessions = self
            .session_store
            .as_ref()
            .and_then(|s| s.list().ok())
            .unwrap_or_default();
    }

    pub fn enter_plan_mode(&mut self) {
        if self.mode != ExecutionMode::Plan {
            self.pre_plan_mode = self.mode;
        }
        self.mode = ExecutionMode::Plan;
        self.shared_mode.set(ExecutionMode::Plan);
        self.show_toast(
            "Plan Mode (read-only) — /execute to implement, Shift+Tab to exit",
            ToastLevel::Info,
        );
    }

    pub fn exit_plan_mode(&mut self) {
        let restored = match self.pre_plan_mode {
            ExecutionMode::Plan => ExecutionMode::Confirm,
            other => other,
        };
        self.mode = restored;
        self.shared_mode.set(restored);
        let mode_label = match restored {
            ExecutionMode::Auto => "AUTO",
            ExecutionMode::Confirm => "CONFIRM",
            ExecutionMode::Plan => "PLAN",
            ExecutionMode::Yolo => "YOLO",
        };
        self.show_toast(
            format!("Exited Plan Mode — restored {mode_label}"),
            ToastLevel::Info,
        );
    }

    pub(super) fn persist_model_pref(&self, model: &str) {
        let Some(ref store) = self.prefs_store else {
            return;
        };
        let mut prefs = store.load().unwrap_or_default();
        if !self.base_url.is_empty() {
            prefs.set_model(&self.base_url, model.to_string());
        }
        let _ = store.save(&prefs);
    }

    pub(super) fn persist_effort_pref(&self, effort: Option<ReasoningEffort>) {
        let Some(ref store) = self.prefs_store else {
            return;
        };
        let mut prefs = store.load().unwrap_or_default();
        prefs.reasoning_effort = effort;
        let _ = store.save(&prefs);
    }

    pub(super) fn persist_context_window_pref(&self, model: &str, tokens: Option<u64>) {
        let Some(ref store) = self.prefs_store else {
            return;
        };
        let mut prefs = store.load().unwrap_or_default();
        prefs.set_context_window(model, tokens);
        let _ = store.save(&prefs);
    }

    /// Mark the session as awaiting an LLM-generated title (only for unset or
    /// prompt-derived titles; manual and generated titles are kept).
    pub(super) fn request_title_generation(&mut self) {
        if !matches!(
            self.session.title_source,
            TitleSource::None | TitleSource::Prompt
        ) {
            return;
        }
        self.title_generating = true;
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
            completion_tokens_details: None,
        };
        self.session.session_cost = self.session_cost;
        if let Err(err) = store.save(&mut self.session) {
            self.push_transcript(TranscriptItem::Error(format!(
                "Failed to save session: {err:#}"
            )));
        } else {
            self.session_persisted = true;
            self.refresh_recent_sessions();
        }
    }

    pub(super) fn toggle_auto_approve(&mut self) {
        match self.mode {
            ExecutionMode::Plan => {
                self.exit_plan_mode();
                return;
            }
            ExecutionMode::Auto => {
                self.mode = ExecutionMode::Yolo;
            }
            ExecutionMode::Yolo => {
                self.mode = ExecutionMode::Confirm;
            }
            ExecutionMode::Confirm => {
                self.mode = ExecutionMode::Auto;
            }
        }
        self.shared_mode.set(self.mode);
        let label = match self.mode {
            ExecutionMode::Auto => "Mode: AUTO (commands execute without prompting)",
            ExecutionMode::Confirm => "Mode: CONFIRM (prompts before each command)",
            ExecutionMode::Plan => "Mode: PLAN (read-only inspection)",
            ExecutionMode::Yolo => {
                "Mode: YOLO (no guardrails — all commands execute automatically)"
            }
        };
        self.show_toast(label, ToastLevel::Info);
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

    pub(super) fn half_page_lines(&self) -> usize {
        ((self.transcript_viewport_height / 2) as usize).max(5)
    }

    pub(super) fn scroll_up(&mut self, lines: usize) {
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

    pub(super) fn scroll_down(&mut self, lines: usize) {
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

    pub fn transcript_item_at(&self, col: u16, row: u16) -> Option<(usize, usize)> {
        let area = self.transcript_area;
        if !Self::rect_contains(area, col, row) {
            return None;
        }
        let row_idx = (row - area.y) as usize;
        self.transcript_row_map.get(row_idx).copied().flatten()
    }

    pub fn resolve_cell_path(&self, item_idx: usize) -> Option<crate::ui::ToolPath> {
        let item = self.transcript.get(item_idx)?;
        match item {
            TranscriptItem::ToolResult { kind, command, .. } => {
                crate::ui::parse_tool_path(kind, command)
            }
            _ => None,
        }
    }

    pub fn copy_path_at(&mut self, item_idx: usize) -> bool {
        let Some(tool_path) = self.resolve_cell_path(item_idx) else {
            return false;
        };
        let full = tool_path.expanded(&self.workdir);
        let display = if tool_path.is_dir && !full.to_string_lossy().ends_with('/') {
            format!("{}/", full.display())
        } else {
            full.to_string_lossy().into_owned()
        };
        self.copy_text_with_label("file path", display);
        true
    }
}

fn detect_git_branch(dir: &std::path::Path) -> Option<String> {
    let mut cur = Some(dir);
    while let Some(d) = cur {
        let dot_git = d.join(".git");
        let head_path = if dot_git.is_dir() {
            dot_git.join("HEAD")
        } else if dot_git.is_file() {
            let content = std::fs::read_to_string(&dot_git).ok()?;
            let gitdir = content.trim().strip_prefix("gitdir:")?.trim();
            let resolved = if std::path::Path::new(gitdir).is_absolute() {
                PathBuf::from(gitdir)
            } else {
                d.join(gitdir)
            };
            resolved.join("HEAD")
        } else {
            cur = d.parent();
            continue;
        };
        let head = std::fs::read_to_string(head_path).ok()?;
        let trimmed = head.trim();
        if let Some(branch) = trimmed.strip_prefix("ref: refs/heads/") {
            return Some(branch.to_string());
        }
        let short: String = trimmed.chars().take(7).collect();
        if short.chars().count() == 7 {
            return Some(short);
        }
        return None;
    }
    None
}

fn strip_transcript_gutter(line: &str) -> &str {
    if let Some(rest) = line.strip_prefix("  │ ") {
        rest
    } else if let Some(rest) = line.strip_prefix("│ ") {
        rest
    } else {
        line
    }
}
