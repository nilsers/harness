//! Slash commands that talk to the agent or the model registry.

use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

use crate::ui::format_compact_tokens;
use harness_core::agent::{run_goal, run_turn, Agent, AgentEvent, ExecutionMode};
use harness_core::config::ReasoningEffort;
use harness_core::llm::LlmClient;
use harness_core::session::TranscriptItem;
use harness_core::upgrade::fetch_latest_version;

use super::super::events::ActiveTask;
use super::super::state::{AgentStatus, App, EffortSelection, ToastLevel};
use super::{apply_model_switch_to_app, parse_context_tokens_arg};

pub(super) async fn plan_cmd<C: LlmClient + 'static>(
    app: &mut App,
    agent: &Arc<Mutex<Agent<C>>>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    let rest = rest.trim();
    if rest.is_empty() {
        app.toggle_plan_mode();
    } else if rest.eq_ignore_ascii_case("on") {
        app.enter_plan_mode();
    } else if rest.eq_ignore_ascii_case("off") {
        if app.mode == ExecutionMode::Plan {
            app.exit_plan_mode();
        } else {
            app.push_transcript(TranscriptItem::Error(
                "Not in Plan Mode. Use /plan <task> to enter Plan Mode.".to_string(),
            ));
            app.scroll_to_bottom();
        }
    } else {
        if active_task.is_some() {
            app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
            return;
        }
        app.enter_plan_mode();
        app.turn_count += 1;
        app.turn_started_at = Some(std::time::Instant::now());
        if let Some(store) = app.snapshots.clone() {
            let label: String = format!("/plan {rest}").chars().take(200).collect();
            tokio::task::spawn_blocking(move || {
                store.checkpoint_turn(&label);
            });
        }
        app.push_transcript(TranscriptItem::User(format!("/plan {rest}")));
        app.scroll_to_bottom();
        app.set_status(AgentStatus::Thinking);

        let task = rest.to_string();
        let agent_clone = Arc::clone(agent);
        let tx_clone = event_tx.clone();
        let handle = tokio::spawn(async move {
            let mut guard = agent_clone.lock().await;
            run_turn(&mut *guard, &task, &tx_clone).await;
        });
        *active_task = Some(ActiveTask::Turn { handle });
    }
}

pub(super) async fn execute_cmd<C: LlmClient + 'static>(
    app: &mut App,
    agent: &Arc<Mutex<Agent<C>>>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    if app.mode != ExecutionMode::Plan {
        app.push_transcript(TranscriptItem::Error(
            "Not in Plan Mode. Use /plan <task> to create a plan first.".to_string(),
        ));
        app.scroll_to_bottom();
        return;
    }
    if active_task.is_some() {
        app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
        return;
    }
    let notes = if rest.trim().is_empty() {
        None
    } else {
        Some(rest.trim().to_string())
    };
    let prompt = harness_core::plan::build_execute_plan_prompt_with_tasks(
        notes.as_deref(),
        app.tasks_enabled,
    );
    app.exit_plan_mode();
    app.turn_count += 1;
    app.turn_started_at = Some(std::time::Instant::now());
    if let Some(store) = app.snapshots.clone() {
        let label: String = format!("/execute {}", rest.trim())
            .chars()
            .take(200)
            .collect();
        tokio::task::spawn_blocking(move || {
            store.checkpoint_turn(&label);
        });
    }
    app.push_transcript(TranscriptItem::User(format!("/execute {}", rest.trim())));
    app.scroll_to_bottom();
    app.set_status(AgentStatus::Thinking);

    let agent_clone = Arc::clone(agent);
    let tx_clone = event_tx.clone();
    let handle = tokio::spawn(async move {
        let mut guard = agent_clone.lock().await;
        run_turn(&mut *guard, &prompt, &tx_clone).await;
    });
    *active_task = Some(ActiveTask::Turn { handle });
}

pub(super) async fn goal_cmd<C: LlmClient + 'static>(
    app: &mut App,
    agent: &Arc<Mutex<Agent<C>>>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    if rest.is_empty() {
        app.push_transcript(TranscriptItem::Error(
            "Usage: /goal <objective>".to_string(),
        ));
        app.scroll_to_bottom();
        return;
    }
    if active_task.is_some() {
        app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
        return;
    }
    if app.mode == ExecutionMode::Plan {
        app.exit_plan_mode();
    }
    let objective = rest.to_string();
    let needs_title = app.session.title_source == harness_core::session::TitleSource::None;
    app.session
        .set_title_from_prompt_if_default(&format!("Goal: {objective}"));
    if needs_title {
        app.request_title_generation();
    }
    app.session_dirty = true;
    app.turn_count += 1;
    app.turn_started_at = Some(std::time::Instant::now());
    if let Some(store) = app.snapshots.clone() {
        let label: String = format!("/goal {objective}").chars().take(200).collect();
        tokio::task::spawn_blocking(move || {
            store.checkpoint_turn(&label);
        });
    }
    app.push_transcript(TranscriptItem::User(format!("/goal {objective}")));
    app.scroll_to_bottom();
    app.set_status(AgentStatus::Thinking);

    let max_goal_iterations = app.max_goal_iterations;
    let compact_tokens = app.compact_tokens;
    let compact_message_count = app.compact_message_count;
    let agent_clone = Arc::clone(agent);
    let tx_clone = event_tx.clone();
    let handle = tokio::spawn(async move {
        let mut guard = agent_clone.lock().await;
        let _ = run_goal(
            &mut *guard,
            &objective,
            None,
            max_goal_iterations,
            compact_tokens,
            compact_message_count,
            tx_clone,
        )
        .await;
    });
    *active_task = Some(ActiveTask::Turn { handle });
}

pub(super) async fn model_cmd<C: LlmClient + 'static>(
    app: &mut App,
    agent: &Arc<Mutex<Agent<C>>>,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    if active_task.is_some() {
        app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
        return;
    }
    let target = rest.trim();
    if !target.is_empty() {
        let mut agent = agent.lock().await;
        let outcome = agent.set_model(target.to_string());
        app.reasoning_effort = agent.reasoning_effort();
        apply_model_switch_to_app(app, target, outcome);
        return;
    }
    if app.model_list_rx.is_some() {
        app.show_toast("Already fetching models…", ToastLevel::Info);
        return;
    }
    app.show_toast("Fetching models…", ToastLevel::Info);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let agent_clone = Arc::clone(agent);
    tokio::spawn(async move {
        let mut guard = agent_clone.lock().await;
        let result = guard.list_models().await;
        let refreshed_active = guard.budgets();
        let _ = tx.send((result, refreshed_active));
    });
    app.model_list_rx = Some(rx);
}

pub(super) async fn context_cmd<C: LlmClient + 'static>(
    app: &mut App,
    agent: &Arc<Mutex<Agent<C>>>,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    let arg = rest.trim();
    if arg.is_empty() {
        let used = app.active_context_tokens();
        let pct = if app.context_window > 0 {
            (used as f64 / app.context_window as f64) * 100.0
        } else {
            0.0
        };
        let compact_str = if app.compact_tokens == 0 {
            format!("disabled (every {} messages)", app.compact_message_count)
        } else {
            format!("{} tokens", format_compact_tokens(app.compact_tokens))
        };
        let info = format!(
            "Model: {}\n\
             Context window: {} tokens (source: {})\n\
             Auto-compact at: {}\n\
             Tool output cap: {} bytes/stream\n\
             Current context: {} / {} tokens ({pct:.1}%)\n\
             Tip: Use `/context <tokens>` (e.g. `/context 32k` or `/context 65536`) to override for this model, or `/context auto` to reset.",
            app.model,
            format_compact_tokens(app.context_window),
            app.context_source,
            compact_str,
            app.max_output_bytes,
            format_compact_tokens(used),
            format_compact_tokens(app.context_window),
        );
        app.push_transcript(TranscriptItem::System(info));
        app.scroll_to_bottom();
        return;
    }
    if active_task.is_some() {
        app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
        return;
    }
    if matches!(
        arg.to_ascii_lowercase().as_str(),
        "auto" | "default" | "reset"
    ) {
        let outcome = agent.lock().await.set_model_context_pref(None);
        app.apply_budgets(outcome.budgets);
        app.context_tokens = outcome.context_tokens;
        app.persist_context_window_pref(&app.model, None);
        app.show_toast(
            format!(
                "Context window reset to {} ({})",
                format_compact_tokens(outcome.budgets.context_window),
                outcome.budgets.source
            ),
            ToastLevel::Success,
        );
        return;
    }
    match parse_context_tokens_arg(arg) {
        Ok(tokens) => {
            let outcome = agent.lock().await.set_model_context_pref(Some(tokens));
            app.apply_budgets(outcome.budgets);
            app.context_tokens = outcome.context_tokens;
            app.persist_context_window_pref(&app.model, Some(tokens));
            let msg = format!(
                "Context window: {} (auto-compact at {}, max tool {}B)",
                format_compact_tokens(outcome.budgets.context_window),
                format_compact_tokens(outcome.budgets.compact_tokens),
                outcome.budgets.max_output_bytes
            );
            app.show_toast(msg, ToastLevel::Success);
        }
        Err(err) => {
            app.push_transcript(TranscriptItem::Error(err));
            app.scroll_to_bottom();
        }
    }
}

pub(super) async fn effort_cmd<C: LlmClient + 'static>(
    app: &mut App,
    agent: &Arc<Mutex<Agent<C>>>,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    let target = rest.trim().to_ascii_lowercase();
    if target.is_empty() {
        app.effort_selection = Some(EffortSelection::new(app.reasoning_effort));
        return;
    }
    if active_task.is_some() {
        app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
        return;
    }
    let parsed = if matches!(target.as_str(), "default" | "auto" | "unset") {
        Ok(None)
    } else {
        target.parse::<ReasoningEffort>().map(Some)
    };
    match parsed {
        Ok(effort) => {
            agent.lock().await.set_reasoning_effort(effort);
            app.reasoning_effort = effort;
            app.persist_effort_pref(&app.model, effort);
            let label = effort.map(|e| e.as_str()).unwrap_or("default");
            app.show_toast(format!("Reasoning effort: {label}"), ToastLevel::Success);
        }
        Err(err) => {
            app.push_transcript(TranscriptItem::Error(err));
            app.scroll_to_bottom();
        }
    }
}

pub(super) async fn compact_cmd<C: LlmClient + 'static>(
    app: &mut App,
    agent: &Arc<Mutex<Agent<C>>>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
) {
    if active_task.is_some() {
        app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
        return;
    }
    app.set_status(AgentStatus::Thinking);
    let agent_clone = Arc::clone(agent);
    let tx_clone = event_tx.clone();
    let handle = tokio::spawn(async move {
        let mut guard = agent_clone.lock().await;
        let compacted = guard.compact_conversation(&tx_clone).await;
        if !compacted {
            let _ = tx_clone.send(AgentEvent::Error(
                "Nothing to compact yet (need more conversation history).".to_string(),
            ));
        }
        let _ = tx_clone.send(AgentEvent::TurnFinished);
    });
    *active_task = Some(ActiveTask::Turn { handle });
}

pub(super) async fn stats_cmd<C: LlmClient + 'static>(
    app: &mut App,
    agent: &Arc<Mutex<Agent<C>>>,
    active_task: &mut Option<ActiveTask>,
) {
    let msg_count = if active_task.is_none() {
        agent.lock().await.message_count()
    } else {
        app.transcript.len()
    };
    let used = app.active_context_tokens();
    let breakdown = if active_task.is_none() {
        agent.lock().await.context_breakdown()
    } else {
        (0, 0, 0)
    };
    let stats = format!(
        "Messages in context: {msg_count}\n\
         Context window: {} / {} tokens (source: {}, auto-compact at {})\n\
         Context breakdown (est.) — system: {}, tools: {}, messages: {}\n\
         Last turn usage — prompt: {}, completion: {}, total: {}",
        format_compact_tokens(used),
        format_compact_tokens(app.context_window),
        app.context_source,
        format_compact_tokens(app.compact_tokens),
        format_compact_tokens(breakdown.0),
        format_compact_tokens(breakdown.1),
        format_compact_tokens(breakdown.2),
        app.prompt_tokens,
        app.completion_tokens,
        app.total_tokens
    );
    app.push_transcript(TranscriptItem::System(stats));
    app.scroll_to_bottom();
}

pub(super) async fn upgrade_cmd(
    app: &mut App,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    if app.upgrade_rx.is_some() || app.upgrade_pending {
        app.push_transcript(TranscriptItem::Error(
            "Upgrade already in progress.".to_string(),
        ));
        app.scroll_to_bottom();
        return;
    }
    let install = rest.trim().eq_ignore_ascii_case("--install");
    if install {
        app.push_transcript(TranscriptItem::System(
            "Downloading and installing update…".to_string(),
        ));
        app.scroll_to_bottom();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let result = harness_core::upgrade::run_upgrade(false, None, false).await;
            let _ = tx.send(result);
        });
        app.upgrade_rx = Some(rx);
    } else {
        if active_task.is_some() {
            app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
            return;
        }
        app.set_status(AgentStatus::Thinking);
        let tx_clone = event_tx.clone();
        let handle = tokio::spawn(async move {
            let result = fetch_latest_version(4).await;
            match result {
                Ok(latest) => {
                    let current = harness_core::upgrade::SemVer::current();
                    if latest > current {
                        let _ = tx_clone.send(AgentEvent::UpgradeAvailable {
                            current: current.to_string(),
                            latest: latest.to_string(),
                        });
                    } else {
                        let _ = tx_clone.send(AgentEvent::Message(format!(
                            "You are up to date — v{current} is the latest.",
                        )));
                    }
                }
                Err(err) => {
                    let _ = tx_clone.send(AgentEvent::Message(format!(
                        "Failed to check for updates: {err:#}",
                    )));
                }
            }
            let _ = tx_clone.send(AgentEvent::TurnFinished);
        });
        *active_task = Some(ActiveTask::Turn { handle });
    }
}

pub(super) async fn skills_cmd<C: LlmClient + 'static>(
    app: &mut App,
    agent: &Arc<Mutex<Agent<C>>>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    if active_task.is_some() || !matches!(app.status, AgentStatus::Idle) {
        app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
        return;
    }

    let rest = rest.trim();
    if rest.is_empty() {
        // Open the skill picker modal
        let registry = harness_core::skills::SkillRegistry::load(&app.workdir);
        let skills = registry.into_vec();
        app.skill_selection = Some(super::super::state::SkillSelection::new(skills));
        return;
    }

    // Split on first Unicode whitespace to preserve multi-line prompts
    let split_pos = rest
        .char_indices()
        .find(|(_, c)| c.is_whitespace())
        .map(|(i, _)| i);

    let (skill_name, task_rest) = match split_pos {
        Some(pos) => (&rest[..pos], Some(&rest[pos..])),
        None => (rest, None),
    };

    let registry = harness_core::skills::SkillRegistry::load(&app.workdir);
    let skill: &harness_core::skills::SkillSpec = match registry.get(skill_name) {
        Some(s) => s,
        None => {
            app.push_transcript(TranscriptItem::Error(format!(
                "Unknown skill '{}'. Type /skills to browse available skills.",
                skill_name
            )));
            app.scroll_to_bottom();
            return;
        }
    };

    let task_prompt = task_rest.map(|s| s.trim()).filter(|s| !s.is_empty());
    let llm_prompt = skill.format_invocation_prompt(task_prompt);

    let _display_name = skill.name.clone();
    let scope_label = skill.scope.as_str();
    let path_display = crate::ui::shorten_home(&skill.skill_md_path.display().to_string());

    // Store original input for history
    let original_input = if let Some(task) = task_prompt {
        format!("/skills {} {}", skill_name, task)
    } else {
        format!("/skills {}", skill_name)
    };

    app.history.push(original_input.clone());
    app.history_idx = None;
    let needs_title = app.session.title_source == harness_core::session::TitleSource::None;
    app.session
        .set_title_from_prompt_if_default(&format!("Skill: {}", skill.name));
    if needs_title {
        app.request_title_generation();
    }
    app.session_dirty = true;
    app.turn_count += 1;
    app.turn_started_at = Some(std::time::Instant::now());
    if let Some(store) = app.snapshots.clone() {
        let label: String = original_input.chars().take(200).collect();
        tokio::task::spawn_blocking(move || {
            store.checkpoint_turn(&label);
        });
    }

    app.push_transcript(TranscriptItem::User(original_input));
    app.push_transcript(TranscriptItem::System(format!(
        "Invoked skill '{}' [{}] ({})",
        skill.name, scope_label, path_display
    )));
    app.scroll_to_bottom();
    app.set_status(AgentStatus::Thinking);

    let agent_clone = Arc::clone(agent);
    let tx_clone = event_tx.clone();
    let handle = tokio::spawn(async move {
        let mut guard = agent_clone.lock().await;
        run_turn(&mut *guard, &llm_prompt, &tx_clone).await;
    });
    *active_task = Some(ActiveTask::Turn { handle });
}
