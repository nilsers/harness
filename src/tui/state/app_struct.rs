use ratatui::layout::Rect;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use crate::agent::{ExecutionMode, SharedExecutionMode};
use crate::config::ReasoningEffort;
use crate::llm::Message;
use crate::markdown::IconMode;
use crate::prefs::PrefsStore;
use crate::session::{Session, SessionStore, SessionSummary, TranscriptItem};
use crate::theme::Theme;

use super::selection::{
    EffortSelection, ModelSelection, SessionSelection, SkillSelection, UpgradeSelection,
};
use super::url::UrlHit;
use super::{
    ActiveGoal, AgentStatus, ContextWindowSource, ExpansionOverride, MouseSelection,
    PendingApproval, PendingMcpAuth, ScrollState, SearchState, Toast, TranscriptCache, VimMode,
};
use std::num::NonZeroUsize;

pub type ModelListResult = (
    anyhow::Result<Vec<(String, crate::model_limits::ModelBudgets)>>,
    crate::model_limits::ModelBudgets,
);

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
    pub history_draft: Option<String>,
    pub scroll_state: ScrollState,
    pub max_scroll: usize,
    pub transcript_viewport_height: u16,
    pub unread_below: bool,
    pub transcript_area: Rect,
    pub transcript_cache: TranscriptCache,
    pub transcript_row_map: Vec<Option<(usize, usize)>>,
    pub visible_cells: Vec<Vec<String>>,
    pub url_hits: Vec<UrlHit>,
    pub selection: Option<MouseSelection>,
    pub last_mouse_down: Option<(u16, u16)>,
    pub last_click_at: Option<Instant>,
    pub last_esc_at: Option<Instant>,
    pub expand_details: bool,
    pub expanded_items: BTreeMap<usize, ExpansionOverride>,
    pub queued_messages: VecDeque<String>,
    pub jobs_dir: Option<PathBuf>,
    /// Whether a background SCIP index run is in flight (`/code index`).
    pub code_indexing: bool,
    pub mcp: Option<Arc<crate::mcp::McpManager>>,
    pub pending_mcp_auth: Option<PendingMcpAuth>,
    pub active_jobs: usize,
    pub slash_selected: usize,
    pub mention_selected: usize,
    pub mention_cache: Option<(String, Vec<PathBuf>)>,
    pub mention_dismissed: bool,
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
    pub vim_pending_op: Option<char>,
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
    pub toast_stack: Vec<Toast>,
    pub show_help_modal: bool,
    pub help_scroll: u16,
    pub help_max_scroll: u16,
    pub stream_started_at: Option<Instant>,
    pub stream_start_tokens: u64,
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
    pub model_list_rx: Option<tokio::sync::oneshot::Receiver<ModelListResult>>,
    pub title_rx: Option<tokio::sync::oneshot::Receiver<(String, String)>>,
}
