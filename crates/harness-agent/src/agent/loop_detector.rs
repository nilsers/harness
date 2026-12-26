const DOOM_LOOP_FAIL_WARN_THRESHOLD: usize = 2;
const DOOM_LOOP_FAIL_ABORT_THRESHOLD: usize = 3;
const DOOM_LOOP_REPEAT_WARN_THRESHOLD: usize = 3;
const DOOM_LOOP_REPEAT_ABORT_THRESHOLD: usize = 4;
const DOOM_LOOP_TIMEOUT_ESCALATION_WARN_THRESHOLD: usize = 4;
const DOOM_LOOP_TIMEOUT_ESCALATION_ABORT_THRESHOLD: usize = 5;
const DOOM_LOOP_CYCLE_WARN_PAIRS: usize = 2;
const DOOM_LOOP_CYCLE_ABORT_PAIRS: usize = 3;
const LOOP_HISTORY_LIMIT: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LoopAction {
    Continue,
    Warn(&'static str),
    Abort(String),
}

#[derive(Debug)]
struct LoopEntry {
    tool_name: String,
    input: String,
    failed: bool,
    timed_out_secs: Option<u64>,
}

#[derive(Debug, Default)]
pub(super) struct LoopDetector {
    recent: Vec<LoopEntry>,
}

fn is_same_call(prev: &LoopEntry, curr: &LoopEntry) -> bool {
    if prev.tool_name != curr.tool_name || prev.input != curr.input {
        return false;
    }
    if let (Some(prev_to), Some(curr_to)) = (prev.timed_out_secs, curr.timed_out_secs) {
        if curr_to > prev_to {
            return false;
        }
    }
    if prev.timed_out_secs.is_some() && curr.timed_out_secs.is_none() {
        return false;
    }
    true
}

impl LoopDetector {
    pub(super) fn record(&mut self, tool_name: &str, input: &str, failed: bool) -> LoopAction {
        self.record_with_timeout(tool_name, input, failed, None)
    }

    pub(super) fn record_with_timeout(
        &mut self,
        tool_name: &str,
        input: &str,
        failed: bool,
        timed_out_secs: Option<u64>,
    ) -> LoopAction {
        self.recent.push(LoopEntry {
            tool_name: tool_name.to_string(),
            input: input.to_string(),
            failed,
            timed_out_secs,
        });
        if self.recent.len() > LOOP_HISTORY_LIMIT {
            let overflow = self.recent.len() - LOOP_HISTORY_LIMIT;
            self.recent.drain(..overflow);
        }

        let mut same_count = 1usize;
        for idx in (1..self.recent.len()).rev() {
            if is_same_call(&self.recent[idx - 1], &self.recent[idx]) {
                same_count += 1;
            } else {
                break;
            }
        }

        let same_fail_count = if failed {
            let mut count = 1usize;
            for idx in (1..self.recent.len()).rev() {
                if self.recent[idx - 1].failed
                    && is_same_call(&self.recent[idx - 1], &self.recent[idx])
                {
                    count += 1;
                } else {
                    break;
                }
            }
            count
        } else {
            0
        };

        let consecutive_timeout_count = if timed_out_secs.is_some() {
            self.recent
                .iter()
                .rev()
                .take_while(|e| {
                    e.tool_name == tool_name && e.input == input && e.timed_out_secs.is_some()
                })
                .count()
        } else {
            0
        };

        if same_fail_count >= DOOM_LOOP_FAIL_ABORT_THRESHOLD {
            return LoopAction::Abort(format!(
                "Doom-loop detected: `{tool_name}` failed {same_fail_count} times in a row with the same input. Stopping turn."
            ));
        }
        if consecutive_timeout_count >= DOOM_LOOP_TIMEOUT_ESCALATION_ABORT_THRESHOLD {
            return LoopAction::Abort(format!(
                "Doom-loop detected: `{tool_name}` timed out {consecutive_timeout_count} times in a row with the same input. Stopping turn."
            ));
        }
        if same_count >= DOOM_LOOP_REPEAT_ABORT_THRESHOLD {
            return LoopAction::Abort(format!(
                "Doom-loop detected: `{tool_name}` was called {same_count} times in a row with the same input. Stopping turn."
            ));
        }

        let cycle_pairs = self.trailing_alternating_pairs();
        if cycle_pairs >= DOOM_LOOP_CYCLE_ABORT_PAIRS {
            return LoopAction::Abort(format!(
                "Doom-loop detected: alternating tool-call cycle repeated {cycle_pairs} times in a row. Stopping turn."
            ));
        }

        if same_fail_count == DOOM_LOOP_FAIL_WARN_THRESHOLD {
            return LoopAction::Warn(
                "\n[guardrail] This exact tool call failed twice in a row. \
                 Change your approach instead of repeating the same command.\n",
            );
        }
        if consecutive_timeout_count == DOOM_LOOP_TIMEOUT_ESCALATION_WARN_THRESHOLD {
            return LoopAction::Warn(
                "\n[guardrail] This command timed out 4 times in a row even with higher timeouts. \
                 Use `background: true` or narrow the command instead of repeating it.\n",
            );
        }
        if same_count == DOOM_LOOP_REPEAT_WARN_THRESHOLD {
            return LoopAction::Warn(
                "\n[guardrail] You have run this exact tool call 3 times in a row. \
                 Stop re-checking and move on to the next step.\n",
            );
        }
        if cycle_pairs == DOOM_LOOP_CYCLE_WARN_PAIRS {
            return LoopAction::Warn(
                "\n[guardrail] You are alternating between the same two tool calls repeatedly. \
                 Change your approach instead of looping.\n",
            );
        }

        LoopAction::Continue
    }

    fn trailing_alternating_pairs(&self) -> usize {
        let len = self.recent.len();
        if len < 4 {
            return 0;
        }
        let b = (&self.recent[len - 1].tool_name, &self.recent[len - 1].input);
        let a = (&self.recent[len - 2].tool_name, &self.recent[len - 2].input);
        if a == b {
            return 0;
        }
        let mut pairs = 1;
        let mut idx = len - 2;
        while idx >= 2 {
            let prev_b = (&self.recent[idx - 1].tool_name, &self.recent[idx - 1].input);
            let prev_a = (&self.recent[idx - 2].tool_name, &self.recent[idx - 2].input);
            if prev_a == a && prev_b == b {
                pairs += 1;
                idx -= 2;
            } else {
                break;
            }
        }
        pairs
    }
}
