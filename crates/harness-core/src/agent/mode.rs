use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use crate::model_limits::ModelBudgets;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSwitchOutcome {
    pub budgets: ModelBudgets,
    pub context_tokens: u64,
    pub exceeds_compact_threshold: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approve,
    Decline,
    ApproveAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

#[derive(Debug, Clone)]
pub struct SharedExecutionMode(Arc<AtomicU8>);

impl SharedExecutionMode {
    pub fn new(mode: ExecutionMode) -> Self {
        Self(Arc::new(AtomicU8::new(mode as u8)))
    }

    pub fn get(&self) -> ExecutionMode {
        match self.0.load(Ordering::Relaxed) {
            0 => ExecutionMode::Auto,
            1 => ExecutionMode::Confirm,
            2 => ExecutionMode::Plan,
            3 => ExecutionMode::Yolo,
            _ => ExecutionMode::Auto,
        }
    }

    pub fn set(&self, mode: ExecutionMode) {
        self.0.store(mode as u8, Ordering::Relaxed);
    }

    pub fn is_plan(&self) -> bool {
        self.get().is_plan()
    }

    pub fn is_auto(&self) -> bool {
        self.get().is_auto()
    }

    pub fn is_yolo(&self) -> bool {
        self.get().is_yolo()
    }
}
