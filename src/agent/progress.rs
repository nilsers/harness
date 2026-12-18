//! Bounded progress nudges: reminders ride existing requests, never start their own.

use std::time::{Duration, Instant};

pub const SILENT_RESPONSES_THRESHOLD: usize = 5;
pub const SILENT_DURATION: Duration = Duration::from_secs(60);
pub const MAX_REMINDERS_PER_TURN: usize = 3;

pub const REMINDER_TEXT: &str = "[harness] The user hasn't heard from you in a while. As you continue, \
keep them updated when there is something to tell: a finding, a change of plan, or a blocker. One short \
sentence is enough; don't narrate internal deliberation or invent progress. If work remains, include the \
update with your next tool call in the same response.";

/// Prompt section appended to the system prompt when progress updates are enabled.
pub const PROMPT_SECTION: &str = "\
## Progress updates\n\
Before your first tool call, state in one sentence what you are about to do. While working, give short \
updates at key moments: when you find something, change direction, or hit a blocker. Brief is good; \
silent is not. One sentence per update is almost always enough. Share useful findings, decisions, and \
next steps, not internal deliberation. Group related operations into one update rather than narrating \
each tool call. Do not invent progress or repeat an update when nothing has changed.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reminder {
    SilentResponseBurst,
    SilentDuration,
}

#[derive(Debug, Default)]
pub struct ProgressTracker {
    silent_responses: usize,
    silent_since: Option<Instant>,
    sent: usize,
}

impl ProgressTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that the model emitted assistant text: a user-facing update.
    pub fn observe_text(&mut self) {
        self.silent_responses = 0;
        self.silent_since = None;
        self.sent = 0;
    }

    /// Record that a reminder was delivered; re-arm the silence windows so
    /// reminders cannot pile up, without resetting the per-turn cap.
    pub fn mark_sent(&mut self) {
        self.silent_responses = 0;
        self.silent_since = None;
        self.sent = self.sent.saturating_add(1);
    }

    pub fn reminders_sent(&self) -> usize {
        self.sent
    }

    /// Which silence threshold (if any) justifies a nudge on this round.
    pub fn check(&self, now: Instant) -> Option<Reminder> {
        if self.sent >= MAX_REMINDERS_PER_TURN {
            return None;
        }
        if self.silent_responses >= SILENT_RESPONSES_THRESHOLD {
            return Some(Reminder::SilentResponseBurst);
        }
        if let Some(since) = self.silent_since {
            if now.saturating_duration_since(since) >= SILENT_DURATION {
                return Some(Reminder::SilentDuration);
            }
        }
        None
    }

    /// Record a model round that produced no user-facing text.
    pub fn note_round_without_text(&mut self, now: Instant) {
        self.silent_responses = self.silent_responses.saturating_add(1);
        if self.silent_since.is_none() {
            self.silent_since = Some(now);
        }
    }

    #[cfg(test)]
    pub(super) fn set_silent_state(
        &mut self,
        silent_responses: usize,
        silent_since: Option<Instant>,
        sent: usize,
    ) {
        self.silent_responses = silent_responses;
        self.silent_since = silent_since;
        self.sent = sent;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fires_on_response_burst_threshold() {
        let mut tracker = ProgressTracker::new();
        tracker.set_silent_state(SILENT_RESPONSES_THRESHOLD - 1, None, 0);
        assert_eq!(tracker.check(Instant::now()), None);
        tracker.set_silent_state(SILENT_RESPONSES_THRESHOLD, None, 0);
        assert_eq!(
            tracker.check(Instant::now()),
            Some(Reminder::SilentResponseBurst)
        );
    }

    #[test]
    fn fires_on_silence_duration() {
        let mut tracker = ProgressTracker::new();
        let start = Instant::now() - SILENT_DURATION;
        tracker.set_silent_state(0, Some(start), 0);
        assert_eq!(
            tracker.check(Instant::now()),
            Some(Reminder::SilentDuration)
        );
    }

    #[test]
    fn caps_reminders_per_turn() {
        let mut tracker = ProgressTracker::new();
        tracker.set_silent_state(SILENT_RESPONSES_THRESHOLD, None, MAX_REMINDERS_PER_TURN);
        assert_eq!(tracker.check(Instant::now()), None);
    }

    #[test]
    fn text_resets_silence_and_cap() {
        let mut tracker = ProgressTracker::new();
        tracker.set_silent_state(SILENT_RESPONSES_THRESHOLD, None, MAX_REMINDERS_PER_TURN);
        tracker.observe_text();
        assert_eq!(tracker.check(Instant::now()), None);
        assert_eq!(tracker.reminders_sent(), 0);
    }

    #[test]
    fn mark_sent_rearms_silence_windows() {
        let mut tracker = ProgressTracker::new();
        tracker.set_silent_state(SILENT_RESPONSES_THRESHOLD, None, 0);
        tracker.mark_sent();
        assert_eq!(tracker.reminders_sent(), 1);
        assert_eq!(
            tracker.check(Instant::now()),
            None,
            "windows must be re-armed after a reminder"
        );
        for _ in 0..SILENT_RESPONSES_THRESHOLD {
            tracker.note_round_without_text(Instant::now());
        }
        assert_eq!(
            tracker.check(Instant::now()),
            Some(Reminder::SilentResponseBurst),
            "new silent rounds after a reminder must be able to trigger again"
        );
    }
}
