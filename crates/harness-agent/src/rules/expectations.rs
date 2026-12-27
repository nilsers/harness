use std::collections::BTreeSet;

use serde::Deserialize;

use crate::tool::{BashArgs, ExecuteCodeArgs};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectationPack {
    version: u64,
    expectations: Vec<Expectation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawExpectationPack {
    version: u64,
    expectations: Vec<Expectation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Expectation {
    id: String,
    trigger: Matcher,
    require: Matcher,
    reminder: String,
    max_reminders: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Matcher {
    tool: String,
    #[serde(default, deserialize_with = "deserialize_present")]
    argument_contains: Option<String>,
    #[serde(default, deserialize_with = "deserialize_present")]
    argument_contains_any: Option<Vec<String>>,
    result: MatchResult,
}

fn deserialize_present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum MatchResult {
    Succeeded,
    Failed,
    Any,
}

#[derive(Debug, Clone, Copy)]
pub enum Observation<'a> {
    Tool {
        tool: &'a str,
        arguments: &'a str,
        failed: bool,
    },
    Mcp {
        tool: &'a str,
        arguments: &'a str,
        failed: bool,
    },
    Bash {
        command: &'a str,
        failed: bool,
    },
    ExecuteCode {
        code: &'a str,
        failed: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingReminder {
    expectation_id: String,
    episode: u64,
    message: String,
    response_received: bool,
}

impl PendingReminder {
    pub fn expectation_id(&self) -> &str {
        &self.expectation_id
    }

    pub fn episode(&self) -> u64 {
        self.episode
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn response_received(&self) -> bool {
        self.response_received
    }
}

#[derive(Debug, Clone, Default)]
struct ExpectationState {
    armed: bool,
    episode: u64,
    armed_order: u64,
    reminders_used: usize,
}

#[derive(Debug, Clone)]
pub struct Expectations {
    pack: ExpectationPack,
    states: Vec<ExpectationState>,
    observation_order: u64,
    pending: Option<(usize, u64)>,
}

impl ExpectationPack {
    pub fn parse(input: &str) -> Result<Self, String> {
        let raw: RawExpectationPack = serde_json::from_str(input).map_err(|err| err.to_string())?;
        let pack = Self {
            version: raw.version,
            expectations: raw.expectations,
        };
        pack.validate()?;
        Ok(pack)
    }

    #[cfg(test)]
    fn expectations_len(&self) -> usize {
        self.expectations.len()
    }

    fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err(format!(
                "unsupported expectations version {}; expected version 1",
                self.version
            ));
        }
        let mut ids = BTreeSet::new();
        for (index, expectation) in self.expectations.iter().enumerate() {
            if expectation.id.trim().is_empty() {
                return Err(format!("expectation {} has an empty id", index + 1));
            }
            if !ids.insert(expectation.id.as_str()) {
                return Err(format!("duplicate expectation id '{}'", expectation.id));
            }
            if expectation.reminder.trim().is_empty() {
                return Err(format!(
                    "expectation '{}' has an empty reminder",
                    expectation.id
                ));
            }
            if expectation.max_reminders == 0 {
                return Err(format!(
                    "expectation '{}' has max_reminders: 0",
                    expectation.id
                ));
            }
            validate_matcher(&expectation.id, "trigger", &expectation.trigger)?;
            validate_matcher(&expectation.id, "require", &expectation.require)?;
        }
        Ok(())
    }
}

fn validate_matcher(id: &str, field: &str, matcher: &Matcher) -> Result<(), String> {
    if matcher.tool.trim().is_empty() {
        return Err(format!("expectation '{id}' {field} has an empty tool"));
    }
    match (&matcher.argument_contains, &matcher.argument_contains_any) {
        (Some(_), Some(_)) => {
            return Err(format!(
                "expectation '{id}' {field} must use exactly one argument matcher"
            ));
        }
        (None, None) => {
            return Err(format!(
                "expectation '{id}' {field} must use exactly one argument matcher"
            ));
        }
        (Some(substring), None) if substring.is_empty() => {
            return Err(format!("expectation '{id}' {field} has an empty substring"));
        }
        (None, Some(substrings)) => {
            if substrings.is_empty() {
                return Err(format!(
                    "expectation '{id}' {field} has an empty substring list"
                ));
            }
            if substrings.iter().any(String::is_empty) {
                return Err(format!("expectation '{id}' {field} has an empty substring"));
            }
        }
        _ => {}
    }
    Ok(())
}

impl Expectations {
    pub fn new(pack: ExpectationPack) -> Self {
        let states = vec![ExpectationState::default(); pack.expectations.len()];
        Self {
            pack,
            states,
            observation_order: 0,
            pending: None,
        }
    }

    pub fn reset(&mut self) {
        self.states.fill(ExpectationState::default());
        self.observation_order = 0;
        self.pending = None;
    }

    pub fn observe(&mut self, observation: Observation<'_>) {
        self.observation_order = self.observation_order.saturating_add(1);
        let matched_requirements: Vec<bool> = self
            .pack
            .expectations
            .iter()
            .enumerate()
            .map(|(index, expectation)| {
                let matched = matcher_matches(&expectation.require, observation);
                if matched {
                    self.states[index].armed = false;
                }
                matched
            })
            .collect();

        for (index, expectation) in self.pack.expectations.iter().enumerate() {
            if matched_requirements[index] || self.states[index].armed {
                continue;
            }
            if matcher_matches(&expectation.trigger, observation) {
                let state = &mut self.states[index];
                state.armed = true;
                state.episode = state.episode.saturating_add(1);
                state.armed_order = self.observation_order;
                state.reminders_used = 0;
            }
        }

        if let Some((pending_index, pending_episode)) = self.pending {
            let state = &self.states[pending_index];
            if !state.armed || state.episode != pending_episode {
                self.pending = None;
            }
        }
    }

    pub fn observe_background_job(&mut self, command: &str, state: &crate::tool::jobs::JobState) {
        let failed = !matches!(
            state,
            crate::tool::jobs::JobState::Done { exit_code: Some(0) }
        );
        self.observe(Observation::Bash { command, failed });
    }

    pub fn observe_batch(&mut self, observations: &[Observation<'_>]) {
        for observation in observations {
            self.observe(*observation);
        }
    }

    pub fn on_finish(&mut self) -> Option<PendingReminder> {
        if self.pending.is_some() {
            return None;
        }
        let (index, _) = self
            .states
            .iter()
            .enumerate()
            .filter(|(index, state)| {
                state.armed && state.reminders_used < self.pack.expectations[*index].max_reminders
            })
            .min_by_key(|(index, state)| (state.armed_order, *index))?;
        let expectation = &self.pack.expectations[index];
        let episode = self.states[index].episode;
        self.pending = Some((index, episode));
        Some(PendingReminder {
            expectation_id: expectation.id.clone(),
            episode,
            message: expectation.reminder.clone(),
            response_received: false,
        })
    }

    pub fn commit_reminder(&mut self, reminder: &mut PendingReminder) {
        if reminder.response_received {
            return;
        }
        reminder.response_received = true;
        let Some((index, episode)) = self.pending else {
            return;
        };
        if reminder.expectation_id != self.pack.expectations[index].id
            || reminder.episode != episode
        {
            return;
        }
        self.pending = None;
        let state = &mut self.states[index];
        if state.episode != episode {
            return;
        }
        state.reminders_used = state.reminders_used.saturating_add(1);
        if state.reminders_used >= self.pack.expectations[index].max_reminders {
            state.armed = false;
        }
    }

    pub fn clear_pending(&mut self) {
        self.pending = None;
    }
}

fn matcher_matches(matcher: &Matcher, observation: Observation<'_>) -> bool {
    let result_matches = match matcher.result {
        MatchResult::Succeeded => !observation_failed(observation),
        MatchResult::Failed => observation_failed(observation),
        MatchResult::Any => true,
    };
    if !result_matches
        || matcher.tool.to_lowercase() != observation_tool(observation).to_lowercase()
    {
        return false;
    }
    let Some(arguments) = observation_arguments(observation) else {
        return false;
    };
    let arguments = arguments.to_lowercase();
    match (&matcher.argument_contains, &matcher.argument_contains_any) {
        (Some(substring), None) => arguments.contains(&substring.to_lowercase()),
        (None, Some(substrings)) => substrings
            .iter()
            .any(|substring| arguments.contains(&substring.to_lowercase())),
        _ => false,
    }
}

fn observation_tool(observation: Observation<'_>) -> &str {
    match observation {
        Observation::Tool { tool, .. } | Observation::Mcp { tool, .. } => tool,
        Observation::Bash { .. } => "bash",
        Observation::ExecuteCode { .. } => "execute_code",
    }
}

fn observation_failed(observation: Observation<'_>) -> bool {
    match observation {
        Observation::Tool { failed, .. }
        | Observation::Mcp { failed, .. }
        | Observation::Bash { failed, .. }
        | Observation::ExecuteCode { failed, .. } => failed,
    }
}

fn observation_arguments(observation: Observation<'_>) -> Option<String> {
    match observation {
        Observation::Bash {
            command: arguments, ..
        }
        | Observation::ExecuteCode {
            code: arguments, ..
        } => Some(arguments.to_string()),
        Observation::Mcp { arguments, .. } => valid_json_object(arguments),
        Observation::Tool {
            tool, arguments, ..
        } => {
            if tool.to_lowercase() == "bash" {
                serde_json::from_str::<BashArgs>(arguments)
                    .ok()
                    .map(|args| args.command)
            } else if tool.to_lowercase() == "execute_code" {
                serde_json::from_str::<ExecuteCodeArgs>(arguments)
                    .ok()
                    .map(|args| args.code)
            } else {
                valid_json_object(arguments)
            }
        }
    }
}

fn valid_json_object(arguments: &str) -> Option<String> {
    match serde_json::from_str::<serde_json::Value>(arguments) {
        Ok(serde_json::Value::Object(_)) => Some(arguments.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ok<T, E: std::fmt::Debug>(result: Result<T, E>) -> T {
        match result {
            Ok(value) => value,
            Err(error) => panic!("test result failed: {error:?}"),
        }
    }

    fn test_some<T>(option: Option<T>) -> T {
        match option {
            Some(value) => value,
            None => panic!("test option was None"),
        }
    }

    fn pack(max_reminders: usize) -> ExpectationPack {
        test_ok(ExpectationPack::parse(&format!(
            r#"{{"version":1,"expectations":[{{"id":"verify","trigger":{{"tool":"bash","argument_contains":"edit","result":"succeeded"}},"require":{{"tool":"bash","argument_contains":"test","result":"succeeded"}},"reminder":"Run tests","max_reminders":{max_reminders}}}]}}"#
        )))
    }

    fn bash(command: &str, failed: bool) -> Observation<'_> {
        Observation::Bash { command, failed }
    }

    fn test_command() -> Observation<'static> {
        bash("cargo test", false)
    }

    #[test]
    fn validates_pack_schema_and_values() {
        let invalid = [
            r#"{"version":2,"expectations":[]}"#,
            r#"{"version":1,"expectations":[],"unknown":true}"#,
            r#"{"version":1,"expectations":[{"id":"x","trigger":{"tool":"bash","argument_contains":"x","result":"any"},"require":{"tool":"bash","argument_contains":"y","result":"any"},"reminder":"r","max_reminders":1,"unknown":true}]}"#,
            r#"{"version":1,"expectations":[{"id":"x","trigger":{"tool":"bash","argument_contains":"x","result":"any"},"require":{"tool":"bash","argument_contains":"y","result":"any"},"reminder":"r","max_reminders":1},{"id":"x","trigger":{"tool":"bash","argument_contains":"x","result":"any"},"require":{"tool":"bash","argument_contains":"y","result":"any"},"reminder":"r","max_reminders":1}]}"#,
            r#"{"version":1,"expectations":[{"id":" ","trigger":{"tool":"bash","argument_contains":"x","result":"any"},"require":{"tool":"bash","argument_contains":"y","result":"any"},"reminder":"r","max_reminders":1}]}"#,
            r#"{"version":1,"expectations":[{"id":"x","trigger":{"tool":"bash","argument_contains":"x","result":"any"},"require":{"tool":"bash","argument_contains":"y","result":"any"},"reminder":" ","max_reminders":1}]}"#,
            r#"{"version":1,"expectations":[{"id":"x","trigger":{"tool":"bash","argument_contains":[],"result":"any"},"require":{"tool":"bash","argument_contains":"y","result":"any"},"reminder":"r","max_reminders":1}]}"#,
            r#"{"version":1,"expectations":[{"id":"x","trigger":{"tool":"bash","argument_contains_any":[],"result":"any"},"require":{"tool":"bash","argument_contains":"y","result":"any"},"reminder":"r","max_reminders":1}]}"#,
            r#"{"version":1,"expectations":[{"id":"x","trigger":{"tool":"bash","argument_contains_any":[""],"result":"any"},"require":{"tool":"bash","argument_contains":"y","result":"any"},"reminder":"r","max_reminders":1}]}"#,
            r#"{"version":1,"expectations":[{"id":"x","trigger":{"tool":"bash","argument_contains":"x","argument_contains_any":["y"],"result":"any"},"require":{"tool":"bash","argument_contains":"y","result":"any"},"reminder":"r","max_reminders":1}]}"#,
            r#"{"version":1,"expectations":[{"id":"x","trigger":{"tool":"bash","result":"any"},"require":{"tool":"bash","argument_contains":"y","result":"any"},"reminder":"r","max_reminders":1}]}"#,
            r#"{"version":1,"expectations":[{"id":"x","trigger":{"tool":"bash","argument_contains":"x","result":"any"},"require":{"tool":"bash","argument_contains":"y","result":"any"},"reminder":"r","max_reminders":0}]}"#,
        ];
        for input in invalid {
            assert!(ExpectationPack::parse(input).is_err(), "accepted {input}");
        }
        assert!(ExpectationPack::parse("not json").is_err());
        assert_eq!(pack(2).expectations_len(), 1);
    }

    #[test]
    fn arms_satisfies_and_ignores_early_requirements() {
        let mut expectations = Expectations::new(pack(2));
        expectations.observe(test_command());
        assert!(expectations.on_finish().is_none());
        expectations.observe(bash("edit file", false));
        let reminder = test_some(expectations.on_finish());
        assert_eq!(reminder.expectation_id(), "verify");
        assert_eq!(reminder.message(), "Run tests");
        assert!(!reminder.response_received());
        expectations.observe(test_command());
        assert!(expectations.on_finish().is_none());
    }

    #[test]
    fn failed_and_any_results_follow_observation_outcome() {
        let pack = test_ok(ExpectationPack::parse(
            r#"{"version":1,"expectations":[{"id":"recovery","trigger":{"tool":"bash","argument_contains":"test","result":"failed"},"require":{"tool":"bash","argument_contains":"test","result":"succeeded"},"reminder":"Fix tests","max_reminders":1}]}"#,
        ));
        let mut expectations = Expectations::new(pack);
        expectations.observe(bash("cargo test", false));
        assert!(expectations.on_finish().is_none());
        expectations.observe(bash("cargo test", true));
        assert!(expectations.on_finish().is_some());
        expectations.clear_pending();
        expectations.observe(bash("cargo test", false));
        assert!(expectations.on_finish().is_none());
    }

    #[test]
    fn requirement_satisfaction_precedes_overlapping_trigger() {
        let pack = test_ok(ExpectationPack::parse(
            r#"{"version":1,"expectations":[{"id":"overlap","trigger":{"tool":"bash","argument_contains":"cargo","result":"any"},"require":{"tool":"bash","argument_contains":"cargo","result":"any"},"reminder":"Remember","max_reminders":2}]}"#,
        ));
        let mut expectations = Expectations::new(pack);
        expectations.observe(bash("cargo test", false));
        assert!(expectations.on_finish().is_none());
        expectations.observe(bash("edit", false));
        assert!(expectations.on_finish().is_none());
    }

    #[test]
    fn one_observation_can_satisfy_an_older_rule_and_arm_a_newer_rule() {
        let pack = test_ok(ExpectationPack::parse(
            r#"{"version":1,"expectations":[{"id":"older","trigger":{"tool":"bash","argument_contains":"edit","result":"succeeded"},"require":{"tool":"bash","argument_contains":"test","result":"succeeded"},"reminder":"older","max_reminders":1},{"id":"newer","trigger":{"tool":"bash","argument_contains":"test","result":"succeeded"},"require":{"tool":"bash","argument_contains":"verify","result":"succeeded"},"reminder":"newer","max_reminders":1}]}"#,
        ));
        let mut expectations = Expectations::new(pack);
        expectations.observe(bash("edit", false));
        expectations.observe(bash("test", false));
        let reminder = test_some(expectations.on_finish());
        assert_eq!(reminder.expectation_id(), "newer");
    }

    #[test]
    fn batches_preserve_order_and_finish_uses_arm_order_then_pack_order() {
        let pack = test_ok(ExpectationPack::parse(
            r#"{"version":1,"expectations":[{"id":"first","trigger":{"tool":"bash","argument_contains":"edit","result":"succeeded"},"require":{"tool":"bash","argument_contains":"test","result":"succeeded"},"reminder":"first","max_reminders":2},{"id":"second","trigger":{"tool":"bash","argument_contains":"edit","result":"succeeded"},"require":{"tool":"bash","argument_contains":"lint","result":"succeeded"},"reminder":"second","max_reminders":2}]}"#,
        ));
        let mut expectations = Expectations::new(pack);
        expectations.observe_batch(&[bash("edit", false), bash("test", false)]);
        assert_eq!(
            test_some(expectations.on_finish()).expectation_id(),
            "second"
        );
        expectations.clear_pending();
        expectations.observe(bash("edit again", false));
        assert_eq!(
            test_some(expectations.on_finish()).expectation_id(),
            "second"
        );
    }

    #[test]
    fn armed_trigger_does_not_reset_budget_and_exhaustion_can_rearm() {
        let mut expectations = Expectations::new(pack(2));
        expectations.observe(bash("edit", false));
        let mut first = test_some(expectations.on_finish());
        expectations.commit_reminder(&mut first);
        assert!(first.response_received());
        expectations.observe(bash("edit again", false));
        let mut second = test_some(expectations.on_finish());
        expectations.commit_reminder(&mut second);
        assert!(expectations.on_finish().is_none());
        expectations.observe(bash("edit after exhaustion", false));
        let third = test_some(expectations.on_finish());
        assert_eq!(third.episode(), 2);
    }

    #[test]
    fn pending_reminder_is_not_selected_twice_and_stale_episode_does_not_commit() {
        let mut expectations = Expectations::new(pack(2));
        expectations.observe(bash("edit", false));
        let mut pending = test_some(expectations.on_finish());
        assert!(expectations.on_finish().is_none());
        expectations.observe(test_command());
        expectations.clear_pending();
        expectations.observe(bash("new edit", false));
        expectations.commit_reminder(&mut pending);
        assert!(pending.response_received());
        assert_eq!(expectations.states[0].reminders_used, 0);
        assert_eq!(expectations.states[0].episode, 2);
    }

    #[test]
    fn builtin_matchers_use_typed_fields_and_unicode_lowercase() {
        let pack = test_ok(ExpectationPack::parse(
            r#"{"version":1,"expectations":[{"id":"typed","trigger":{"tool":"BASH","argument_contains":"ÄPFEL","result":"succeeded"},"require":{"tool":"execute_code","argument_contains":"print('✓')","result":"succeeded"},"reminder":"r","max_reminders":1}]}"#,
        ));
        let mut expectations = Expectations::new(pack);
        expectations.observe(Observation::Tool {
            tool: "bash",
            arguments: r#"{"command":"echo äpfel","timeout_secs":30}"#,
            failed: false,
        });
        assert!(expectations.on_finish().is_some());
        expectations.clear_pending();
        expectations.observe(Observation::Tool {
            tool: "bash",
            arguments: r#"{"command":"echo safe","timeout_secs":"ÄPFEL"}"#,
            failed: false,
        });
        expectations.observe(Observation::Tool {
            tool: "execute_code",
            arguments: r#"{"code":"PRINT('✓')"}"#,
            failed: false,
        });
        assert!(expectations.on_finish().is_none());
    }

    #[test]
    fn invalid_builtin_and_non_object_mcp_arguments_never_match() {
        let mut expectations = Expectations::new(pack(1));
        expectations.observe(Observation::Tool {
            tool: "bash",
            arguments: r#"{"command":"edit","timeout_secs":false}"#,
            failed: false,
        });
        expectations.observe(Observation::Mcp {
            tool: "bash",
            arguments: r#"["edit"]"#,
            failed: false,
        });
        assert!(expectations.on_finish().is_none());
        expectations.observe(Observation::Mcp {
            tool: "bash",
            arguments: r#"{"command":"EDIT"}"#,
            failed: false,
        });
        assert!(expectations.on_finish().is_some());
    }

    #[test]
    fn background_job_outcomes_map_to_success_and_failure() {
        let pack = test_ok(ExpectationPack::parse(
            r#"{"version":1,"expectations":[{"id":"recovery","trigger":{"tool":"bash","argument_contains":"test","result":"failed"},"require":{"tool":"bash","argument_contains":"test","result":"succeeded"},"reminder":"r","max_reminders":1}]}"#,
        ));
        for (state, should_arm) in [
            (
                crate::tool::jobs::JobState::Done { exit_code: Some(0) },
                false,
            ),
            (
                crate::tool::jobs::JobState::Done { exit_code: Some(1) },
                true,
            ),
            (crate::tool::jobs::JobState::Done { exit_code: None }, true),
            (crate::tool::jobs::JobState::TimedOut, true),
            (crate::tool::jobs::JobState::Killed, true),
        ] {
            let mut expectations = Expectations::new(pack.clone());
            expectations.observe_background_job("cargo test", &state);
            assert_eq!(expectations.on_finish().is_some(), should_arm);
        }
    }

    #[test]
    fn reference_pack_maps_harness_components_to_requirements() {
        let pack = test_ok(ExpectationPack::parse(include_str!(
            "../../tests/fixtures/expectations-harness.json"
        )));
        assert_eq!(pack.expectations_len(), 9);
        for (command, satisfied, remaining) in [
            (
                "harness run test",
                &["verify-after-bash-edit"][..],
                &["format-after-bash-edit", "lint-after-bash-edit"][..],
            ),
            (
                "harness run check",
                &[
                    "verify-after-bash-edit",
                    "format-after-bash-edit",
                    "lint-after-bash-edit",
                ][..],
                &[][..],
            ),
            (
                "harness run verify",
                &[
                    "verify-after-bash-edit",
                    "format-after-bash-edit",
                    "lint-after-bash-edit",
                ][..],
                &[][..],
            ),
        ] {
            let mut expectations = Expectations::new(pack.clone());
            expectations.observe(bash("git apply change.patch", false));
            expectations.observe(bash(command, false));
            for id in satisfied {
                assert!(
                    !expectations.states
                        [test_some(pack.expectations.iter().position(|e| &e.id == id))]
                    .armed
                );
            }
            let reminder = expectations.on_finish();
            assert_eq!(
                reminder.as_ref().map(PendingReminder::expectation_id),
                remaining.first().copied()
            );
        }
        for (failed_command, recovery_command) in [
            ("cargo test", "harness run test"),
            ("cargo clippy", "harness run lint"),
            ("cargo check", "cargo check"),
            ("cargo fmt", "cargo fmt"),
        ] {
            let mut expectations = Expectations::new(pack.clone());
            expectations.observe(bash(failed_command, true));
            assert!(expectations.on_finish().is_some());
            expectations.clear_pending();
            expectations.observe(bash(recovery_command, false));
            assert!(
                expectations.on_finish().is_none(),
                "{recovery_command} did not recover {failed_command}"
            );
        }
        let mut expectations = Expectations::new(pack.clone());
        expectations.observe(bash("cargo add serde", false));
        expectations.observe(bash("harness run check", true));
        assert_eq!(
            test_some(expectations.on_finish()).expectation_id(),
            "deps-after-cargo-change"
        );
    }

    #[test]
    fn reset_clears_episodes_pending_and_budgets() {
        let mut expectations = Expectations::new(pack(1));
        expectations.observe(bash("edit", false));
        let mut reminder = test_some(expectations.on_finish());
        expectations.commit_reminder(&mut reminder);
        expectations.reset();
        assert!(expectations.on_finish().is_none());
        expectations.observe(bash("edit", false));
        assert_eq!(test_some(expectations.on_finish()).episode(), 1);
    }

    #[test]
    fn satisfying_pending_rule_clears_pending_so_second_armed_rule_can_fire() {
        let pack = test_ok(ExpectationPack::parse(
            r#"{"version":1,"expectations":[{"id":"first","trigger":{"tool":"bash","argument_contains":"edit","result":"succeeded"},"require":{"tool":"bash","argument_contains":"test","result":"succeeded"},"reminder":"run tests","max_reminders":2},{"id":"second","trigger":{"tool":"bash","argument_contains":"edit","result":"succeeded"},"require":{"tool":"bash","argument_contains":"lint","result":"succeeded"},"reminder":"run lint","max_reminders":2}]}"#,
        ));
        let mut expectations = Expectations::new(pack);
        expectations.observe(bash("edit file", false));
        let first = test_some(expectations.on_finish());
        assert_eq!(first.expectation_id(), "first");
        // Satisfy "first" without calling clear_pending(); pending must clear automatically.
        expectations.observe(bash("cargo test", false));
        let second = test_some(expectations.on_finish());
        assert_eq!(second.expectation_id(), "second");
    }
}
