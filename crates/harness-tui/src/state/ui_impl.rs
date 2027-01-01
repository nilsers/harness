use ratatui::layout::Rect;
use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::markdown::IconMode;
use crate::theme::Theme;
use harness_agent::agent::ExecutionMode;
use harness_agent::config::ReasoningEffort;
use harness_agent::llm::Usage;
use harness_agent::model_limits::{resolve_default_budgets, ModelBudgets};
use harness_agent::session::{unix_now, Session, TitleSource, TranscriptItem};

use super::git::detect_git_branch;
use super::gutter::strip_transcript_gutter;
use super::selection::SessionSelection;
use super::{
    AgentStatus, ExpansionOverride, MouseSelection, ScrollState, SearchState, Toast, ToastLevel,
    TranscriptCache, UiState,
};

impl UiState {
    pub fn new(
        model: String,
        workdir_display: String,
        is_mlx: bool,
        mode: ExecutionMode,
        theme: Theme,
    ) -> Self {
        let workdir = PathBuf::from(&workdir_display);
        let snapshots = harness_agent::snapshots::SnapshotStore::for_workdir(&workdir);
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
            mode_epoch: 0,
            pending_approve_all_epoch: None,
            agent: None,
            pre_plan_mode,
            debug_mode: false,
            session,
            session_store: None,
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
            history_draft: None,
            scroll_state: ScrollState::FollowBottom,
            max_scroll: 0,
            transcript_viewport_height: 0,
            unread_below: false,
            transcript_area: Rect::default(),
            transcript_cache: TranscriptCache::default(),
            transcript_row_map: Vec::new(),
            visible_cells: Vec::new(),
            url_hits: Vec::new(),
            selection: None,
            last_mouse_down: None,
            last_click_at: None,
            expand_details: false,
            expanded_items: BTreeMap::new(),
            attachment_store: harness_agent::image::AttachmentStore::global().ok(),
            pending_images: Vec::new(),
            queued_messages: VecDeque::new(),
            jobs_dir: None,
            mcp: None,
            pending_mcp_auth: None,
            pending_elicitation: None,
            elicitation_queue: VecDeque::new(),
            active_jobs: 0,
            slash_selected: 0,
            mention_selected: 0,
            mention_cache: None,
            mention_dismissed: false,
            status: AgentStatus::Idle,
            status_started_at: None,
            reasoning_started_at: None,
            tool_started_at: None,
            live_tool_call_id: None,
            live_tool_output: VecDeque::new(),
            live_tool_partial: String::new(),
            spinner_tick: 0,
            pending_approval: None,
            approval_queue: VecDeque::new(),
            approval_scroll: 0,
            rename_mode: None,
            session_selection: None,
            session_sidebar: None,
            provider_selection: None,
            model_selection: None,
            effort_selection: None,
            turn_count: 0,
            last_esc_at: None,
            vim_mode: None,
            vim_pending_op: None,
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
            notify_mode: harness_agent::prefs::NotifyMode::default(),
            turn_started_at: None,
            system_prompt_tokens: 0,
            system_prompt_text: String::new(),
            show_system_prompt_modal: false,
            system_prompt_scroll: 0,
            toast: None,
            toast_stack: Vec::new(),
            show_help_modal: false,
            help_scroll: 0,
            help_max_scroll: 0,
            stream_started_at: None,
            stream_start_tokens: 0,
            search: SearchState::default(),
            last_input_width: 80,
            jump_pill_area: None,
            tasks_enabled: true,
            tasks: harness_agent::tasks::TaskList::default(),
            show_tasks_drawer: false,
            tasks_bar_area: None,
            decisions_enabled: true,
            decisions: harness_agent::decisions::DecisionLog::open_in_memory(),
            show_decisions_modal: false,
            decisions_scroll: 0,
            sidebar_area: None,
            sidebar_item_rects: Vec::new(),
            collapsible_header_rows: Vec::new(),
            mouse_capture: true,
            should_quit: false,
            upgrade_pending: false,
            skill_selection: None,
            mcp_selection: None,
            upgrade_selection: None,
            upgrade_rx: None,
            model_list_rx: None,
            title_rx: None,
            pending_snapshot_finish: None,
        }
    }

    pub fn show_toast(&mut self, message: impl Into<String>, level: ToastLevel) {
        self.toast_stack.push(Toast {
            message: message.into(),
            level,
            expires_at: Instant::now() + Duration::from_secs(3),
        });
        const MAX_STACK: usize = 4;
        if self.toast_stack.len() > MAX_STACK {
            let excess = self.toast_stack.len() - MAX_STACK;
            self.toast_stack.drain(..excess);
        }
        self.refresh_toast();
    }

    fn refresh_toast(&mut self) {
        self.toast_stack.retain(|t| Instant::now() < t.expires_at);
        self.toast = self.toast_stack.last().cloned();
    }

    pub fn expire_toast(&mut self) -> bool {
        let before = self.toast.as_ref().map(|t| (t.message.clone(), t.level));
        self.refresh_toast();
        let after = self.toast.as_ref().map(|t| (t.message.clone(), t.level));
        before != after
    }

    /// Tokens emitted per second during the current streaming phase.
    pub fn stream_tokens_per_sec(&self) -> Option<f64> {
        let started = self.stream_started_at?;
        let elapsed = started.elapsed().as_secs_f64();
        if elapsed < 0.05 {
            return None;
        }
        let emitted = self
            .completion_tokens
            .saturating_sub(self.stream_start_tokens);
        if emitted == 0 {
            return None;
        }
        Some(emitted as f64 / elapsed)
    }

    /// Toggle the per-item expansion override. With `expand_details` off the
    /// default is collapsed, so the first toggle expands; the second flips
    /// back to an explicit collapsed override.
    pub fn toggle_item_expanded(&mut self, idx: usize) {
        let flipped = match self.expanded_items.get(&idx).copied() {
            Some(ExpansionOverride::Expanded) => ExpansionOverride::Collapsed,
            _ => ExpansionOverride::Expanded,
        };
        self.expanded_items.insert(idx, flipped);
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

    pub(crate) fn set_status(&mut self, next: AgentStatus) {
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

    pub(crate) fn mark_unread_if_manual(&mut self) {
        if matches!(self.scroll_state, ScrollState::Manual(_)) {
            self.unread_below = true;
        }
    }

    pub async fn mcp_inventory(&self) -> harness_agent::mcp::McpInventory {
        match &self.mcp {
            Some(mgr) => mgr.inventory().await,
            None => harness_agent::mcp::McpInventory::empty(),
        }
    }

    pub(crate) fn push_transcript(&mut self, item: TranscriptItem) {
        self.transcript.push(item);
        while self.transcript_timestamps.len() + 1 < self.transcript.len() {
            self.transcript_timestamps.push(0);
        }
        self.transcript_timestamps.push(unix_now());
    }

    pub(crate) fn toggle_session_sidebar(&mut self) {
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

    pub(crate) fn flush_streaming(&mut self) {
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

    pub fn attach_image(
        &mut self,
        att: harness_agent::image::ImageAttachment,
    ) -> Result<bool, String> {
        if self
            .pending_images
            .iter()
            .any(|existing| existing.id == att.id)
        {
            return Ok(false);
        }
        if self.pending_images.len() >= harness_agent::image::MAX_IMAGES_PER_TURN {
            return Err(format!(
                "Maximum {} images per message reached",
                harness_agent::image::MAX_IMAGES_PER_TURN
            ));
        }
        self.pending_images.push(att);
        Ok(true)
    }

    /// Clear all session-scoped transient UI state so nothing leaks across
    /// `/resume`, sidebar session switching, or `/new`.
    pub(crate) fn reset_transient_session_state(&mut self) {
        self.queued_messages.clear();
        self.streaming_content.clear();
        self.streaming_reasoning.clear();
        self.clear_live_tool_output();
        self.pending_images.clear();
        self.title_rx = None;
        self.title_generating = false;
        self.active_goal = None;
        self.active_jobs = 0;
        self.search = SearchState::default();
        self.selection = None;
        self.rename_mode = None;
        self.input.clear();
        self.cursor = 0;
        self.history.clear();
        self.history_idx = None;
        self.history_draft = None;
        self.turn_started_at = None;
        self.tool_started_at = None;
        self.reasoning_started_at = None;
        self.stream_started_at = None;
        self.pending_snapshot_finish = None;
        self.approval_scroll = 0;
        if let Some(pending) = self.pending_approval.take() {
            let _ = pending
                .reply
                .send(harness_agent::agent::ApprovalDecision::Decline);
        }
        while let Some(pending) = self.approval_queue.pop_front() {
            let _ = pending
                .reply
                .send(harness_agent::agent::ApprovalDecision::Decline);
        }
        if let Some(pending) = self.pending_elicitation.take() {
            let _ = pending.reply.send(harness_agent::mcp::ElicitReply::Decline(
                "session switched".to_string(),
            ));
        }
        while let Some(pending) = self.elicitation_queue.pop_front() {
            let _ = pending.reply.send(harness_agent::mcp::ElicitReply::Decline(
                "session switched".to_string(),
            ));
        }
        self.set_status(AgentStatus::Idle);
    }

    pub fn apply_loaded_session(&mut self, session: Session) {
        self.prompt_tokens = session.usage.prompt_tokens;
        self.completion_tokens = session.usage.completion_tokens;
        self.total_tokens = session.usage.total_tokens;
        self.session_cost = session.session_cost;
        self.context_tokens = 0;
        self.transcript = if session.transcript.is_empty() && !session.log.is_empty() {
            session.log.project_transcript()
        } else {
            session.transcript.clone()
        };
        self.transcript_timestamps = session.transcript_timestamps.clone();
        self.turn_count = self
            .transcript
            .iter()
            .filter(|item| {
                matches!(
                    item,
                    TranscriptItem::User(_) | TranscriptItem::UserWithImages { .. }
                )
            })
            .count();
        self.expanded_items.clear();
        self.reset_transient_session_state();
        self.snapshots = harness_agent::snapshots::SnapshotStore::for_workdir(&session.workdir)
            .or_else(|| harness_agent::snapshots::SnapshotStore::for_workdir(&self.workdir));
        let label = format!("Resumed #{} — {}", session.id, session.title);
        self.session = session;
        self.session_dirty = false;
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
            || self.pending_elicitation.is_some()
            || self.show_help_modal
            || self.show_system_prompt_modal
            || self.show_decisions_modal
            || self.effort_selection.is_some()
            || self.provider_selection.is_some()
            || self.model_selection.is_some()
            || self.session_selection.is_some()
            || self.upgrade_selection.is_some()
            || self.skill_selection.is_some()
            || self.mcp_selection.is_some()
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

    pub(crate) fn sync_mode(&mut self) {
        self.mode_epoch = self.mode_epoch.saturating_add(1);
        if let Some(ref handle) = self.agent {
            handle.set_mode(self.mode);
        }
    }

    pub fn enter_plan_mode(&mut self) {
        if self.mode != ExecutionMode::Plan {
            self.pre_plan_mode = self.mode;
        }
        self.mode = ExecutionMode::Plan;
        self.sync_mode();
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
        self.sync_mode();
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

    pub(crate) fn persist_model_pref(&self, model: &str) {
        let Some(ref store) = self.prefs_store else {
            return;
        };
        let mut prefs = store.load().unwrap_or_default();
        prefs.set_current_model(model);
        if !self.base_url.is_empty() {
            prefs.set_model(&self.base_url, model.to_string());
        }
        let _ = store.save(&prefs);
    }

    pub(crate) fn persist_effort_pref(&self, model: &str, effort: Option<ReasoningEffort>) {
        let Some(ref store) = self.prefs_store else {
            return;
        };
        let mut prefs = store.load().unwrap_or_default();
        prefs.set_reasoning_effort(model, effort);
        let _ = store.save(&prefs);
    }

    pub(crate) fn persist_context_window_pref(&self, model: &str, tokens: Option<u64>) {
        let Some(ref store) = self.prefs_store else {
            return;
        };
        let mut prefs = store.load().unwrap_or_default();
        prefs.set_context_window(model, tokens);
        let _ = store.save(&prefs);
    }

    /// Mark the session as awaiting an LLM-generated title (only for unset or
    /// prompt-derived titles; manual and generated titles are kept).
    pub(crate) fn request_title_generation(&mut self) {
        if !matches!(
            self.session.title_source,
            TitleSource::None | TitleSource::Prompt
        ) {
            return;
        }
        self.title_generating = true;
    }

    pub(crate) fn persist_session(&mut self, log: harness_agent::domain_log::SessionLog) {
        if !self.session_dirty {
            return;
        }
        let Some(ref store) = self.session_store else {
            return;
        };
        self.session.log = log;
        self.session.transcript = self.transcript.clone();
        self.session.transcript_timestamps = self.transcript_timestamps.clone();
        self.session.usage = Usage {
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
            total_tokens: self.total_tokens,
            ..Default::default()
        };
        self.session.session_cost = self.session_cost;
        if let Err(err) = store.save(&mut self.session) {
            self.push_transcript(TranscriptItem::Error(format!(
                "Failed to save session: {err:#}"
            )));
        } else {
            self.session_persisted = true;
            self.session_dirty = false;
            self.refresh_recent_sessions();
        }
    }

    pub(crate) fn toggle_auto_approve(&mut self) {
        match self.mode {
            ExecutionMode::Plan => {
                self.exit_plan_mode();
                return;
            }
            ExecutionMode::Auto | ExecutionMode::Yolo => {
                self.mode = ExecutionMode::Confirm;
            }
            ExecutionMode::Confirm => {
                self.mode = ExecutionMode::Auto;
            }
        }
        self.sync_mode();
        let label = match self.mode {
            ExecutionMode::Auto => "Mode: AUTO (commands execute without prompting)",
            ExecutionMode::Confirm => "Mode: CONFIRM (prompts before each command)",
            ExecutionMode::Plan => "Mode: PLAN (read-only inspection)",
            ExecutionMode::Yolo => {
                "Mode: YOLO (no guardrails — all commands execute automatically)"
            }
        };
        let level = if matches!(self.mode, ExecutionMode::Yolo) {
            ToastLevel::Warning
        } else {
            ToastLevel::Info
        };
        self.show_toast(label, level);
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll_state = ScrollState::FollowBottom;
        self.unread_below = false;
    }

    pub(crate) fn scroll_to_top(&mut self) {
        self.selection = None;
        if self.max_scroll > 0 {
            self.scroll_state = ScrollState::Manual(0);
        }
    }

    pub(crate) fn half_page_lines(&self) -> usize {
        ((self.transcript_viewport_height / 2) as usize).max(5)
    }

    pub(crate) fn scroll_up(&mut self, lines: usize) {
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

    pub(crate) fn scroll_down(&mut self, lines: usize) {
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

    pub fn open_url_at(&mut self, col: u16, row: u16) -> bool {
        let area = self.transcript_area;
        if !Self::rect_contains(area, col, row) {
            return false;
        }
        let row_idx = (row - area.y) as usize;
        let Some(hit) = self
            .url_hits
            .iter()
            .find(|h| {
                h.row == row_idx && col >= area.x + h.start as u16 && col < area.x + h.end as u16
            })
            .cloned()
        else {
            return false;
        };
        if harness_agent::browser::is_ssh_session() {
            self.copy_text_with_label("link", hit.url);
            return true;
        }
        if harness_agent::browser::try_open_browser(&hit.url) {
            self.show_toast("Opened link in browser", ToastLevel::Success);
            true
        } else {
            self.push_transcript(TranscriptItem::Error(
                "Could not open a browser on this system".to_string(),
            ));
            self.scroll_to_bottom();
            false
        }
    }
}
