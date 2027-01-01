//! Slash commands that talk to the agent or the model registry.

use tokio::sync::mpsc;

use crate::ui::format_compact_tokens;
use crate::upgrade::fetch_latest_version;
use harness_agent::agent::{AgentEvent, AgentHandle, CancelToken, ExecutionMode};
use harness_agent::config::ReasoningEffort;
use harness_agent::session::TranscriptItem;

use super::super::events::{next_task_gen, ActiveTask};
use super::{apply_model_switch_to_app, parse_context_tokens_arg};
use crate::state::{AgentStatus, EffortSelection, ToastLevel, UiState};

pub(super) async fn plan_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
    _event_tx: &mpsc::UnboundedSender<AgentEvent>,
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
        app.session_dirty = true;
        app.turn_count += 1;
        app.turn_started_at = Some(std::time::Instant::now());
        if let Some(prev) = app.pending_snapshot_finish.take() {
            let _ = prev.await;
        }
        if let Some(store) = app.snapshots.clone() {
            let label: String = format!("/plan {rest}").chars().take(200).collect();
            let _ = tokio::task::spawn_blocking(move || {
                store.checkpoint_turn(&label);
            })
            .await;
        }
        app.push_transcript(TranscriptItem::User(format!("/plan {rest}")));
        app.scroll_to_bottom();
        app.set_status(AgentStatus::Thinking);

        let cancel = agent.submit_turn(rest.to_string(), Vec::new());
        *active_task = Some(ActiveTask::Turn {
            cancel,
            track_snapshot: true,
        });
    }
}

pub(super) async fn execute_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
    _event_tx: &mpsc::UnboundedSender<AgentEvent>,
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
    let prompt = harness_agent::plan::build_execute_plan_prompt_with_tasks(
        notes.as_deref(),
        app.tasks_enabled,
    );
    app.exit_plan_mode();
    app.session_dirty = true;
    app.turn_count += 1;
    app.turn_started_at = Some(std::time::Instant::now());
    if let Some(prev) = app.pending_snapshot_finish.take() {
        let _ = prev.await;
    }
    if let Some(store) = app.snapshots.clone() {
        let label: String = format!("/execute {}", rest.trim())
            .chars()
            .take(200)
            .collect();
        let _ = tokio::task::spawn_blocking(move || {
            store.checkpoint_turn(&label);
        })
        .await;
    }
    app.push_transcript(TranscriptItem::User(format!("/execute {}", rest.trim())));
    app.scroll_to_bottom();
    app.set_status(AgentStatus::Thinking);

    let cancel = agent.submit_turn(prompt, Vec::new());
    *active_task = Some(ActiveTask::Turn {
        cancel,
        track_snapshot: true,
    });
}

pub(super) async fn goal_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
    _event_tx: &mpsc::UnboundedSender<AgentEvent>,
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
    let needs_title = app.session.title_source == harness_agent::session::TitleSource::None;
    app.session
        .set_title_from_prompt_if_default(&format!("Goal: {objective}"));
    if needs_title {
        app.request_title_generation();
    }
    app.session_dirty = true;
    app.turn_count += 1;
    app.turn_started_at = Some(std::time::Instant::now());
    if let Some(prev) = app.pending_snapshot_finish.take() {
        let _ = prev.await;
    }
    if let Some(store) = app.snapshots.clone() {
        let label: String = format!("/goal {objective}").chars().take(200).collect();
        let _ = tokio::task::spawn_blocking(move || {
            store.checkpoint_turn(&label);
        })
        .await;
    }
    app.push_transcript(TranscriptItem::User(format!("/goal {objective}")));
    app.scroll_to_bottom();
    app.set_status(AgentStatus::Thinking);

    let (cancel, _outcome_rx) = agent.submit_goal(
        objective,
        Vec::new(),
        None,
        app.max_goal_iterations,
        app.compact_tokens,
        app.compact_message_count,
    );
    *active_task = Some(ActiveTask::Turn {
        cancel,
        track_snapshot: true,
    });
}

pub(crate) fn open_provider_picker(app: &mut UiState) {
    let cfg = match harness_agent::providers::ProviderStore::load_global() {
        Ok(cfg) => cfg,
        Err(err) => {
            app.show_toast(
                format!("Failed to load providers.json: {err:#} (using built-ins)"),
                ToastLevel::Warning,
            );
            harness_agent::providers::ProvidersConfig::default()
        }
    };
    app.provider_selection = Some(crate::state::ProviderSelection::from_config(
        &cfg,
        &app.base_url,
        app.is_mlx,
    ));
}

pub(crate) fn fetch_models_for_provider(
    app: &mut UiState,
    agent: &AgentHandle,
    mut provider: crate::state::ProviderOption,
) {
    if app.model_list_rx.is_some() {
        app.show_toast("Already fetching models…", ToastLevel::Info);
        return;
    }

    let is_custom_current = provider.source_label == "current";
    if !is_custom_current {
        let cfg = harness_agent::providers::ProviderStore::load_global().unwrap_or_default();
        if let Ok(resolved) = cfg.resolve(&provider.name) {
            match harness_agent::providers::resolve_runtime_api_key(&resolved.profile) {
                Ok(key) => {
                    let is_openrouter = resolved.profile.is_openrouter();
                    let needs_key = is_openrouter
                        || (!resolved.profile.is_mlx() && !resolved.profile.is_local());
                    if needs_key && key.as_deref().map(str::trim).unwrap_or("").is_empty() {
                        let hint = if is_openrouter {
                            "run `harness login openrouter` or set OPENROUTER_API_KEY"
                        } else if let Some(ref env_name) = resolved.profile.api_key_env {
                            return app.show_toast(
                                format!("Missing API key for {} — set {env_name}", provider.name),
                                ToastLevel::Warning,
                            );
                        } else {
                            "set OPENAI_API_KEY or configure api_key_env in providers.json"
                        };
                        app.show_toast(
                            format!("Missing API key for {} — {hint}", provider.name),
                            ToastLevel::Warning,
                        );
                        return;
                    }
                    provider.api_key = key;
                }
                Err(err) => {
                    app.show_toast(
                        format!("Failed to load credentials for {}: {err:#}", provider.name),
                        ToastLevel::Warning,
                    );
                    return;
                }
            }
        }
    }

    app.show_toast(
        format!("Fetching models from {}…", provider.name),
        ToastLevel::Info,
    );
    let (tx, rx) = tokio::sync::oneshot::channel();
    let agent_clone = agent.clone();
    tokio::spawn(async move {
        let fallback_budgets = agent_clone.snapshot().budgets;
        let list_res = if is_custom_current {
            agent_clone.list_models().await
        } else {
            agent_clone
                .list_models_for_endpoint(provider.base_url.clone(), provider.api_key.clone())
                .await
        };
        let payload = match list_res {
            Ok((list, refreshed)) => (Some(provider), Ok(list), refreshed),
            Err(err) => (Some(provider), Err(err), fallback_budgets),
        };
        let _ = tx.send(payload);
    });
    app.model_list_rx = Some(rx);
}

pub(super) async fn model_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    if active_task.is_some() {
        app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
        return;
    }
    let target = rest.trim();
    if !target.is_empty() {
        if let Some(outcome) = agent.set_model(target.to_string()).await {
            app.reasoning_effort = agent.snapshot().reasoning_effort;
            apply_model_switch_to_app(app, target, outcome);
        }
        return;
    }
    open_provider_picker(app);
}

pub(super) async fn context_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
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
        if let Some(outcome) = agent.set_model_context_pref(None).await {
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
        }
        return;
    }
    match parse_context_tokens_arg(arg) {
        Ok(tokens) => {
            if let Some(outcome) = agent.set_model_context_pref(Some(tokens)).await {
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
        }
        Err(err) => {
            app.push_transcript(TranscriptItem::Error(err));
            app.scroll_to_bottom();
        }
    }
}

pub(super) async fn effort_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    let target = rest.trim().to_ascii_lowercase();
    if target.is_empty() {
        app.effort_selection = Some(EffortSelection::with_supported(
            app.reasoning_effort,
            &agent.supported_reasoning_efforts(),
        ));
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
            if effort.is_some() && !agent.supported_reasoning_efforts().contains(&effort) {
                app.push_transcript(TranscriptItem::Error(format!(
                    "Reasoning effort '{}' is not supported by model '{}'.",
                    effort.map(|e| e.as_str()).unwrap_or("default"),
                    app.model
                )));
                app.scroll_to_bottom();
                return;
            }
            agent.set_reasoning_effort(effort).await;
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

pub(super) async fn compact_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
    _event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
) {
    if active_task.is_some() {
        app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
        return;
    }
    app.set_status(AgentStatus::Thinking);
    let cancel = CancelToken::new();
    let cancel_for_task = cancel.clone();
    let agent_clone = agent.clone();
    tokio::spawn(async move {
        let _ = agent_clone.compact_with_cancel(cancel_for_task).await;
    });
    *active_task = Some(ActiveTask::Turn {
        cancel,
        track_snapshot: false,
    });
}

pub(super) async fn stats_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
    active_task: &mut Option<ActiveTask>,
) {
    let snap = agent.snapshot();
    let msg_count = if active_task.is_none() {
        snap.message_count
    } else {
        app.transcript.len()
    };
    let used = app.active_context_tokens();
    let breakdown = if active_task.is_none() {
        snap.context_breakdown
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
    app: &mut UiState,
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
            let result = crate::upgrade::run_upgrade(false, None, false).await;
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
        let task_gen = next_task_gen();
        let handle = tokio::spawn(async move {
            let result = fetch_latest_version(4).await;
            match result {
                Ok(latest) => {
                    let current = crate::upgrade::SemVer::current();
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
            let _ = tx_clone.send(AgentEvent::BackgroundTaskFinished { task_gen });
        });
        *active_task = Some(ActiveTask::Background { handle, task_gen });
    }
}

pub(super) async fn skills_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
    _event_tx: &mpsc::UnboundedSender<AgentEvent>,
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
        let registry = harness_agent::skills::SkillRegistry::load(&app.workdir);
        let skills = registry.into_vec();
        app.skill_selection = Some(crate::state::SkillSelection::new(skills));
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

    let registry = harness_agent::skills::SkillRegistry::load(&app.workdir);
    let skill: &harness_agent::skills::SkillSpec = match registry.get(skill_name) {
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
    let needs_title = app.session.title_source == harness_agent::session::TitleSource::None;
    app.session
        .set_title_from_prompt_if_default(&format!("Skill: {}", skill.name));
    if needs_title {
        app.request_title_generation();
    }
    app.session_dirty = true;
    app.turn_count += 1;
    app.turn_started_at = Some(std::time::Instant::now());
    if let Some(prev) = app.pending_snapshot_finish.take() {
        let _ = prev.await;
    }
    if let Some(store) = app.snapshots.clone() {
        let label: String = original_input.chars().take(200).collect();
        let _ = tokio::task::spawn_blocking(move || {
            store.checkpoint_turn(&label);
        })
        .await;
    }

    app.push_transcript(TranscriptItem::User(original_input));
    app.push_transcript(TranscriptItem::System(format!(
        "Invoked skill '{}' [{}] ({})",
        skill.name, scope_label, path_display
    )));
    app.scroll_to_bottom();
    app.set_status(AgentStatus::Thinking);

    let cancel = agent.submit_turn(llm_prompt, Vec::new());
    *active_task = Some(ActiveTask::Turn {
        cancel,
        track_snapshot: true,
    });
}
