mod git;
mod gutter;
mod input;
mod reducer;
mod selection;
mod ui_impl;
mod ui_struct;
pub mod url;

pub use reducer::{classify_submit, InputState, SubmitKind};
pub use ui_struct::UiState;

pub use selection::*;

use crate::markdown::IconMode;
use crate::theme::Palette;
use harness_agent::agent::ApprovalDecision;
use harness_agent::image::ImageAttachment;
use harness_agent::mcp::types::{ElicitReply, ElicitRequest};
use harness_agent::model_limits::ContextWindowSource;
use harness_agent::session::TranscriptItem;
use harness_agent::tool::ToolRoute;
use ratatui::text::Line;
use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::time::Instant;
use tokio::sync::oneshot;

#[cfg(test)]
pub use crate::mention::{candidates_for, find_mention};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedPrompt {
    pub text: String,
    pub images: Vec<ImageAttachment>,
}

impl QueuedPrompt {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            images: Vec::new(),
        }
    }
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
pub struct PendingElicitation {
    pub server: String,
    pub tool: String,
    pub request: ElicitRequest,
    pub reply: oneshot::Sender<ElicitReply>,
}

#[derive(Debug)]
pub struct PendingMcpAuth {
    pub attempt_id: u64,
    pub server_name: String,
    pub paste_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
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

/// Per-item override of the global collapse state. When an item is expanded
/// (or collapsed) by the user, its rendering flips relative to `expand_details`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpansionOverride {
    Expanded,
    Collapsed,
}

#[derive(Debug, Default)]
pub struct TranscriptCache {
    pub generation: u64,
    pub width: u16,
    pub expand_details: bool,
    pub expanded_overrides: BTreeMap<usize, ExpansionOverride>,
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
        expanded_overrides: &BTreeMap<usize, ExpansionOverride>,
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
