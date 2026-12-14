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
use crate::session::{unix_now, Session, SessionStore, SessionSummary, TranscriptItem};
use crate::theme::{Palette, Theme};
use crate::tool::ToolKind;
use std::num::NonZeroUsize;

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
    pub kind: ToolKind,
    pub command: String,
    pub timeout_secs: u64,
    pub warning: Option<String>,
    pub background: Option<u64>,
    pub reply: oneshot::Sender<ApprovalDecision>,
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

pub const EFFORT_OPTIONS: &[(Option<ReasoningEffort>, &str, &str)] = &[
    (None, "default", "Server default (omit reasoning_effort)"),
    (Some(ReasoningEffort::None), "none", "Disable reasoning"),
    (
        Some(ReasoningEffort::Minimal),
        "minimal",
        "Lightest reasoning budget",
    ),
    (Some(ReasoningEffort::Low), "low", "Fast, brief reasoning"),
    (
        Some(ReasoningEffort::Medium),
        "medium",
        "Balanced reasoning depth",
    ),
    (
        Some(ReasoningEffort::High),
        "high",
        "Deepest reasoning budget",
    ),
];

pub struct EffortSelection {
    pub selected_index: usize,
    pub current_effort: Option<ReasoningEffort>,
}

impl EffortSelection {
    pub fn new(current_effort: Option<ReasoningEffort>) -> Self {
        let selected_index = EFFORT_OPTIONS
            .iter()
            .position(|(opt, _, _)| *opt == current_effort)
            .unwrap_or(0);
        Self {
            selected_index,
            current_effort,
        }
    }
}

pub struct ModelSelection {
    pub models: Vec<String>,
    pub context_windows: std::collections::BTreeMap<String, u64>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub current_model: String,
    pub filter: String,
    pub filter_active: bool,
}

impl ModelSelection {
    #[cfg(test)]
    pub fn new(models: Vec<String>, current_model: String) -> Self {
        let context_windows = models
            .iter()
            .map(|m| {
                let b = resolve_default_budgets(m, false);
                (m.clone(), b.context_window)
            })
            .collect();
        let selected_index = models.iter().position(|m| m == &current_model).unwrap_or(0);
        Self {
            models,
            context_windows,
            selected_index,
            scroll_offset: 0,
            current_model,
            filter: String::new(),
            filter_active: false,
        }
    }

    pub fn with_budgets(entries: Vec<(String, ModelBudgets)>, current_model: String) -> Self {
        let mut models = Vec::with_capacity(entries.len());
        let mut context_windows = std::collections::BTreeMap::new();
        for (id, budgets) in entries {
            context_windows.insert(id.clone(), budgets.context_window);
            models.push(id);
        }
        let selected_index = models.iter().position(|m| m == &current_model).unwrap_or(0);
        Self {
            models,
            context_windows,
            selected_index,
            scroll_offset: 0,
            current_model,
            filter: String::new(),
            filter_active: false,
        }
    }

    pub fn context_window_for(&self, model: &str) -> Option<u64> {
        self.context_windows.get(model).copied()
    }

    pub fn filtered_models(&self) -> Vec<&str> {
        let needle = self.filter.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return self.models.iter().map(String::as_str).collect();
        }
        self.models
            .iter()
            .filter(|m| m.to_ascii_lowercase().contains(&needle))
            .map(String::as_str)
            .collect()
    }

    pub fn clamp_selection(&mut self) {
        let len = self.filtered_models().len();
        if len == 0 {
            self.selected_index = 0;
            self.scroll_offset = 0;
        } else if self.selected_index >= len {
            self.selected_index = len - 1;
        }
    }
}

pub struct SessionSelection {
    pub sessions: Vec<SessionSummary>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub current_session_id: String,
    pub filter: String,
    pub filter_active: bool,
    pub confirm_delete: Option<String>,
}

impl SessionSelection {
    pub fn new(sessions: Vec<SessionSummary>, current_session_id: String) -> Self {
        Self {
            sessions,
            selected_index: 0,
            scroll_offset: 0,
            current_session_id,
            filter: String::new(),
            filter_active: false,
            confirm_delete: None,
        }
    }

    pub fn filtered_sessions(&self) -> Vec<&SessionSummary> {
        let needle = self.filter.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return self.sessions.iter().collect();
        }
        self.sessions
            .iter()
            .filter(|s| {
                s.title.to_ascii_lowercase().contains(&needle)
                    || s.id.to_ascii_lowercase().contains(&needle)
                    || s.model.to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    pub fn clamp_selection(&mut self) {
        let len = self.filtered_sessions().len();
        if len == 0 {
            self.selected_index = 0;
            self.scroll_offset = 0;
        } else if self.selected_index >= len {
            self.selected_index = len - 1;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeSelectionState {
    /// Show version info and "Upgrade" action
    Available {
        current_version: String,
        latest_version: String,
    },
}

pub struct UpgradeSelection {
    pub state: UpgradeSelectionState,
}

impl UpgradeSelection {
    pub fn new_available(current: &str, latest: &str) -> Self {
        Self {
            state: UpgradeSelectionState::Available {
                current_version: current.to_string(),
                latest_version: latest.to_string(),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillModalView {
    List,
    Detail { scroll: u16 },
}

pub struct SkillSelection {
    pub skills: Vec<crate::skills::SkillSpec>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub filter: String,
    pub filter_active: bool,
    pub view: SkillModalView,
}

impl SkillSelection {
    pub fn new(skills: Vec<crate::skills::SkillSpec>) -> Self {
        Self {
            skills,
            selected_index: 0,
            scroll_offset: 0,
            filter: String::new(),
            filter_active: false,
            view: SkillModalView::List,
        }
    }

    pub fn filtered_skills(&self) -> Vec<&crate::skills::SkillSpec> {
        let needle = self.filter.trim().to_lowercase();
        if needle.is_empty() {
            return self.skills.iter().collect();
        }
        self.skills
            .iter()
            .filter(|s| {
                s.name.to_lowercase().contains(&needle)
                    || s.description.to_lowercase().contains(&needle)
                    || s.scope.as_str().contains(&needle)
                    || s.origin.dir_label().contains(&needle)
            })
            .collect()
    }

    pub fn clamp_selection(&mut self) {
        let len = self.filtered_skills().len();
        if len == 0 {
            self.selected_index = 0;
            self.scroll_offset = 0;
        } else if self.selected_index >= len {
            self.selected_index = len - 1;
        }
    }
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
    pub visible_cells: Vec<Vec<String>>,
    pub selection: Option<MouseSelection>,
    pub expand_details: bool,
    pub expanded_items: BTreeSet<usize>,
    pub queued_messages: VecDeque<String>,
    pub jobs_dir: Option<PathBuf>,
    pub active_jobs: usize,
    pub slash_selected: usize,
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
            visible_cells: Vec::new(),
            selection: None,
            expand_details: false,
            expanded_items: BTreeSet::new(),
            queued_messages: VecDeque::new(),
            jobs_dir: None,
            active_jobs: 0,
            slash_selected: 0,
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
        self.context_tokens = 0;
        self.transcript = session.transcript.clone();
        self.transcript_timestamps = session.transcript_timestamps.clone();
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
            ExecutionMode::Plan => unreachable!(),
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
            ExecutionMode::Plan => unreachable!(),
        };
        self.show_toast(label, ToastLevel::Info);
    }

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
