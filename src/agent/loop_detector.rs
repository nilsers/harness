const DOOM_LOOP_FAIL_WARN_THRESHOLD: usize = 2;
const DOOM_LOOP_FAIL_ABORT_THRESHOLD: usize = 3;
const DOOM_LOOP_REPEAT_WARN_THRESHOLD: usize = 3;
const DOOM_LOOP_REPEAT_ABORT_THRESHOLD: usize = 4;
const DOOM_LOOP_CYCLE_WARN_PAIRS: usize = 2;
const DOOM_LOOP_CYCLE_ABORT_PAIRS: usize = 3;
const LOOP_HISTORY_LIMIT: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LoopAction {
    Continue,
    Warn(&'static str),
    Abort(String),
}

#[derive(Debug, Default)]
pub(super) struct LoopDetector {
    /// Recent tool calls: `(tool_name, input, failed)`.
    recent: Vec<(String, String, bool)>,
}

impl LoopDetector {
    pub(super) fn record(&mut self, tool_name: &str, input: &str, failed: bool) -> LoopAction {
        self.recent
            .push((tool_name.to_string(), input.to_string(), failed));
        if self.recent.len() > LOOP_HISTORY_LIMIT {
            let overflow = self.recent.len() - LOOP_HISTORY_LIMIT;
            self.recent.drain(..overflow);
        }

        let same_count = self
            .recent
            .iter()
            .rev()
            .take_while(|(n, inp, _)| n == tool_name && inp == input)
            .count();

        let same_fail_count = if failed {
            self.recent
                .iter()
                .rev()
                .take_while(|(n, inp, f)| *f && n == tool_name && inp == input)
                .count()
        } else {
            0
        };

        if same_fail_count >= DOOM_LOOP_FAIL_ABORT_THRESHOLD {
            return LoopAction::Abort(format!(
                "Doom-loop detected: `{tool_name}` failed {same_fail_count} times in a row with the same input. Stopping turn."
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
        let b = (&self.recent[len - 1].0, &self.recent[len - 1].1);
        let a = (&self.recent[len - 2].0, &self.recent[len - 2].1);
        if a == b {
            return 0;
        }
        let mut pairs = 1;
        let mut idx = len - 2;
        while idx >= 2 {
            let prev_b = (&self.recent[idx - 1].0, &self.recent[idx - 1].1);
            let prev_a = (&self.recent[idx - 2].0, &self.recent[idx - 2].1);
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
