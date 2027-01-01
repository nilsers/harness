use serde::{Deserialize, Serialize};

use crate::model_limits::ModelBudgets;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSwitchOutcome {
    pub budgets: ModelBudgets,
    pub context_tokens: u64,
    pub exceeds_compact_threshold: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approve,
    Decline,
    ApproveAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum ExecutionMode {
    Auto = 0,
    Confirm = 1,
    Plan = 2,
    Yolo = 3,
}

impl ExecutionMode {
    pub fn is_auto(self) -> bool {
        self == ExecutionMode::Auto
    }

    pub fn is_plan(self) -> bool {
        self == ExecutionMode::Plan
    }

    pub fn is_yolo(self) -> bool {
        self == ExecutionMode::Yolo
    }
}
