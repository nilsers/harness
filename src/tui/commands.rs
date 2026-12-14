use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;

use crate::agent::{Agent, AgentEvent, ExecutionMode, ModelSwitchOutcome};
use crate::config::ReasoningEffort;
use crate::debug_log;
use crate::llm::LlmClient;
use crate::markdown::IconMode;
use crate::model_limits::{MAX_PLAUSIBLE_CONTEXT_WINDOW, MIN_CONTEXT_WINDOW};
use crate::session::{Session, TranscriptItem};
use crate::ui::format_compact_tokens;
use crate::upgrade::fetch_latest_version;

use super::clipboard::CopyTarget;
use super::state::{
    AgentStatus, App, EffortSelection, ModelSelection, SessionSelection, ToastLevel,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlashCommandSpec {
    pub name: &'static str,
    pub args: &'static str,
    pub description: &'static str,
    pub takes_args: bool,
}

pub const SLASH_COMMANDS: &[SlashCommandSpec] = &[
    SlashCommandSpec {
        name: "/plan",
        args: "[on|off|<task>]",
        description: "Enter/exit Plan Mode (read-only research)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/execute",
        args: "[notes]",
        description: "Exit Plan Mode and implement the plan",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/goal",
        args: "<objective>",
        description: "Run autonomous goal mode",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/model",
        args: "[name]",
        description: "Select or switch the active LLM model",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/context",
        args: "[<tokens>|auto]",
        description: "Inspect or override the active model's context window",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/effort",
        args: "[default|none|minimal|low|medium|high]",
        description: "Select or set reasoning effort level",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/resume",
        args: "[id]",
        description: "List and resume saved sessions",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/sessions",
        args: "",
        description: "Toggle recent sessions sidebar (Ctrl+S)",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/new",
        args: "",
        description: "Start a new session",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/rename",
        args: "<title>",
        description: "Rename current session",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/clear",
        args: "",
        description: "Clear conversation history",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/compact",
        args: "",
        description: "Compact conversation history",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/copy",
        args: "[code|tool|all]",
        description: "Copy output or code block to clipboard",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/auto",
        args: "",
        description: "Toggle auto-approve (Ctrl+A)",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/jobs",
        args: "[list|kill <id>]",
        description: "List or kill background jobs",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/debug",
        args: "[on|off|<path>]",
        description: "Toggle verbose debug logging to a file",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/stats",
        args: "",
        description: "Show message count and token usage",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/upgrade",
        args: "[--install]",
        description: "Check for newer versions (--install to auto-apply)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/help",
        args: "",
        description: "Show available commands",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/history",
        args: "[count]",
        description: "Show recent input history",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/skills",
        args: "[<name> [prompt]]",
        description: "Browse, inspect, or invoke user & project skills",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/icons",
        args: "[nerd|unicode]",
        description: "Inspect or switch Markdown icon set (nerd or unicode)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/quit",
        args: "",
        description: "Quit harness",
        takes_args: false,
    },
];

pub fn matching_slash_commands(input: &str) -> Vec<&'static SlashCommandSpec> {
    if !input.starts_with('/') || input.contains(' ') || input.contains('\n') {
        return Vec::new();
    }
    let needle = input.to_ascii_lowercase();
    SLASH_COMMANDS
        .iter()
        .filter(|spec| spec.name.starts_with(&needle))
        .collect()
}

pub(super) async fn handle_slash_command<C: LlmClient + 'static>(
    app: &mut App,
    rest: &str,
    agent: &Arc<Mutex<Agent<C>>>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<JoinHandle<()>>,
) {
    let (cmd, rest) = rest.split_once(' ').unwrap_or((rest, ""));
    let cmd = cmd.to_lowercase();

    match cmd.as_str() {
        "/help" => {
            let mut lines = vec!["Commands:".to_string()];
            for spec in SLASH_COMMANDS {
                let usage = if spec.args.is_empty() {
                    spec.name.to_string()
                } else {
                    format!("{} {}", spec.name, spec.args)
                };
                lines.push(format!("  {usage:<24} — {}", spec.description));
            }
            lines.push(
                "Shortcuts: Ctrl+J/Shift+Enter newline | Ctrl+S sessions | Ctrl+E expand/collapse | Ctrl+Y copy | Shift+Tab plan | Ctrl+A auto | Tab complete"
                    .to_string(),
            );
            app.push_transcript(TranscriptItem::System(lines.join("\n")));
            app.scroll_to_bottom();
        }
        "/debug" => {
            let arg = rest.trim();
            let enable_target: Option<Option<std::path::PathBuf>> = if arg.is_empty() {
                if app.debug_mode {
                    None
                } else {
                    Some(None)
                }
            } else if arg.eq_ignore_ascii_case("on") {
                Some(None)
            } else if arg.eq_ignore_ascii_case("off") {
                None
            } else {
                let expanded = if let Some(stripped) = arg.strip_prefix("~/") {
                    std::env::var_os("HOME")
                        .map(|h| std::path::PathBuf::from(h).join(stripped))
                        .unwrap_or_else(|| std::path::PathBuf::from(arg))
                } else {
                    std::path::PathBuf::from(arg)
                };
                Some(Some(expanded))
            };

            match enable_target {
                Some(custom_path) => match debug_log::enable(custom_path) {
                    Ok(path) => {
                        app.debug_mode = true;
                        debug_log::log(
                            "debug",
                            &format!(
                                "Debug mode enabled via /debug (model={} mode={:?} workdir={})",
                                app.model,
                                app.mode,
                                app.workdir.display()
                            ),
                        );
                        if !app.system_prompt_text.is_empty() {
                            debug_log::log_block(
                                "debug.system_prompt",
                                "active system prompt",
                                &app.system_prompt_text,
                            );
                        }
                        let msg = format!("Debug mode ON — logging to {}", path.display());
                        app.push_transcript(TranscriptItem::System(msg.clone()));
                        app.scroll_to_bottom();
                        app.show_toast(msg, ToastLevel::Info);
                    }
                    Err(err) => {
                        app.push_transcript(TranscriptItem::Error(format!(
                            "Failed to enable debug mode: {err:#}"
                        )));
                        app.scroll_to_bottom();
                    }
                },
                None => {
                    if app.debug_mode {
                        debug_log::disable();
                        app.debug_mode = false;
                        app.push_transcript(TranscriptItem::System("Debug mode OFF.".to_string()));
                        app.scroll_to_bottom();
                        app.show_toast("Debug mode OFF", ToastLevel::Info);
                    } else {
                        app.show_toast("Debug mode is already OFF", ToastLevel::Info);
                    }
                }
            }
        }
        "/sessions" => {
            app.toggle_session_sidebar();
        }
        "/icons" => {
            let arg = rest.trim();
            if arg.is_empty() {
                app.push_transcript(TranscriptItem::System(format!(
                    "Current icon mode: {} (use `/icons nerd` or `/icons unicode` to switch).",
                    app.icon_mode
                )));
                app.scroll_to_bottom();
            } else {
                match arg.parse::<IconMode>() {
                    Ok(mode) => {
                        app.icon_mode = mode;
                        if let Some(ref store) = app.prefs_store {
                            let mut prefs = store.load().unwrap_or_default();
                            prefs.icon_mode = Some(mode);
                            let _ = store.save(&prefs);
                        }
                        let msg = format!("Icon mode set to {mode}.");
                        app.push_transcript(TranscriptItem::System(msg.clone()));
                        app.scroll_to_bottom();
                        app.show_toast(msg, ToastLevel::Info);
                    }
                    Err(err) => {
                        app.push_transcript(TranscriptItem::Error(err));
                        app.scroll_to_bottom();
                    }
                }
            }
        }
        "/copy" => {
            let target = match rest.trim().to_ascii_lowercase().as_str() {
                "all" => CopyTarget::All,
                "tool" => CopyTarget::LastTool,
                "code" => CopyTarget::LastCodeBlock,
                _ => CopyTarget::LastAssistant,
            };
            app.copy_output(target);
        }
        "/plan" => {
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
                app.push_transcript(TranscriptItem::User(format!("/plan {rest}")));
                app.scroll_to_bottom();
                app.set_status(AgentStatus::Thinking);

                let task = rest.to_string();
                let agent_clone = Arc::clone(agent);
                let tx_clone = event_tx.clone();
                let handle = tokio::spawn(async move {
                    let mut guard = agent_clone.lock().await;
                    guard.run_turn(&task, tx_clone).await;
                });
                *active_task = Some(handle);
            }
        }
        "/execute" | "/exec" => {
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
            let prompt = crate::plan::build_execute_plan_prompt(notes.as_deref());
            app.exit_plan_mode();
            app.push_transcript(TranscriptItem::User(format!("/execute {}", rest.trim())));
            app.scroll_to_bottom();
            app.set_status(AgentStatus::Thinking);

            let agent_clone = Arc::clone(agent);
            let tx_clone = event_tx.clone();
            let handle = tokio::spawn(async move {
                let mut guard = agent_clone.lock().await;
                guard.run_turn(&prompt, tx_clone).await;
            });
            *active_task = Some(handle);
        }
        "/goal" => {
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
            app.session
                .set_title_from_prompt_if_default(&format!("Goal: {objective}"));
            app.session_dirty = true;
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
                let _ = guard
                    .run_goal(
                        &objective,
                        None,
                        max_goal_iterations,
                        compact_tokens,
                        compact_message_count,
                        tx_clone,
                    )
                    .await;
            });
            *active_task = Some(handle);
        }
        "/model" => {
            if active_task.is_some() {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                return;
            }
            let target = rest.trim();
            if !target.is_empty() {
                let outcome = agent.lock().await.set_model(target.to_string());
                apply_model_switch_to_app(app, target, outcome);
                return;
            }
            let mut guard = agent.lock().await;
            let result = guard.list_models().await;
            let refreshed_active = guard.budgets();
            drop(guard);
            app.apply_budgets(refreshed_active);
            match result {
                Ok(mut entries) => {
                    if !entries.iter().any(|(id, _)| id == &app.model) {
                        entries.insert(0, (app.model.clone(), refreshed_active));
                    }
                    app.model_selection =
                        Some(ModelSelection::with_budgets(entries, app.model.clone()));
                }
                Err(err) => {
                    app.push_transcript(TranscriptItem::Error(format!(
                        "Failed to fetch models: {err:#}"
                    )));
                    app.scroll_to_bottom();
                }
            }
        }
        "/context" => {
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
        "/effort" => {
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
                    app.persist_effort_pref(effort);
                    let label = effort.map(|e| e.as_str()).unwrap_or("default");
                    app.show_toast(format!("Reasoning effort: {label}"), ToastLevel::Success);
                }
                Err(err) => {
                    app.push_transcript(TranscriptItem::Error(err));
                    app.scroll_to_bottom();
                }
            }
        }
        "/resume" => {
            let rest = rest.trim();
            let Some(ref store) = app.session_store else {
                app.push_transcript(TranscriptItem::Error(
                    "Session storage is unavailable.".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            };
            if rest.is_empty() {
                match store.list() {
                    Ok(list) => {
                        if list.is_empty() {
                            app.push_transcript(TranscriptItem::Error(
                                "No saved sessions found.".to_string(),
                            ));
                        } else {
                            app.session_selection =
                                Some(SessionSelection::new(list, app.session.id.clone()));
                        }
                    }
                    Err(err) => {
                        app.push_transcript(TranscriptItem::Error(format!("{err:#}")));
                    }
                }
                app.scroll_to_bottom();
                return;
            }
            if active_task.is_some() {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                return;
            }
            match store.load(rest) {
                Ok(loaded) => {
                    let mut guard = agent.lock().await;
                    guard.load_messages(loaded.messages.clone());
                    guard.set_cumulative_tokens(loaded.usage.total_tokens);
                    let ctx_tok = guard.context_tokens();
                    drop(guard);
                    app.apply_loaded_session(loaded);
                    app.context_tokens = ctx_tok;
                }
                Err(err) => {
                    app.push_transcript(TranscriptItem::Error(format!("{err:#}")));
                    app.scroll_to_bottom();
                }
            }
        }
        "/new" => {
            if active_task.is_some() {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                return;
            }
            agent.lock().await.clear_history();
            app.session = Session::new(app.model.clone(), app.workdir.clone());
            app.session_dirty = false;
            app.session_persisted = false;
            app.transcript.clear();
            app.transcript_timestamps.clear();
            app.expanded_items.clear();
            app.selection = None;
            app.search = Default::default();
            app.scroll_to_bottom();
            app.prompt_tokens = 0;
            app.completion_tokens = 0;
            app.total_tokens = 0;
            app.context_tokens = 0;
            app.refresh_recent_sessions();
            app.push_transcript(TranscriptItem::System(format!(
                "Started new session {}.",
                app.session.id
            )));
        }
        "/rename" => {
            if rest.is_empty() {
                app.push_transcript(TranscriptItem::Error(
                    "Usage: /rename <new title>".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            }
            app.session.title = rest.to_string();
            app.session_dirty = true;
            if active_task.is_none() {
                let snapshot = agent.lock().await.messages().to_vec();
                app.persist_session(snapshot);
            }
            app.push_transcript(TranscriptItem::System(format!(
                "Renamed session {} to \"{}\".",
                app.session.id, app.session.title
            )));
            app.scroll_to_bottom();
        }
        "/clear" => {
            if active_task.is_some() {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                return;
            }
            agent.lock().await.clear_history();
            app.transcript.clear();
            app.transcript_timestamps.clear();
            app.expanded_items.clear();
            app.selection = None;
            app.search = Default::default();
            app.prompt_tokens = 0;
            app.completion_tokens = 0;
            app.total_tokens = 0;
            app.context_tokens = 0;
            app.scroll_to_bottom();
            app.push_transcript(TranscriptItem::System("Conversation cleared.".to_string()));
        }
        "/compact" => {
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
            *active_task = Some(handle);
        }
        "/auto" => {
            app.toggle_auto_approve();
        }
        "/stats" => {
            let msg_count = if active_task.is_none() {
                agent.lock().await.message_count()
            } else {
                app.transcript.len()
            };
            let used = app.active_context_tokens();
            let stats = format!(
                "Messages in context: {msg_count}\n\
                 Context window: {} / {} tokens (source: {}, auto-compact at {})\n\
                 Last turn usage — prompt: {}, completion: {}, total: {}",
                format_compact_tokens(used),
                format_compact_tokens(app.context_window),
                app.context_source,
                format_compact_tokens(app.compact_tokens),
                app.prompt_tokens,
                app.completion_tokens,
                app.total_tokens
            );
            app.push_transcript(TranscriptItem::System(stats));
            app.scroll_to_bottom();
        }
        "/jobs" => {
            use crate::tool::jobs;
            let arg = rest.trim();
            let result = if arg.is_empty() || arg == "list" {
                let dir = app.jobs_dir.clone().unwrap_or_else(jobs::jobs_dir);
                let mut jobs = jobs::list_jobs_in(&dir);
                jobs.retain(|j| {
                    if j.state.is_running() {
                        let settled = jobs::refresh_job_meta_settled(&dir, j.clone());
                        settled.state == j.state
                    } else {
                        true
                    }
                });
                let list = jobs::format_list(&jobs);
                if list.is_empty() {
                    "No background jobs.".to_string()
                } else {
                    list
                }
            } else if let Some(id) = arg
                .strip_prefix("kill ")
                .and_then(|v| v.trim().parse::<u64>().ok())
            {
                let dir = app.jobs_dir.clone().unwrap_or_else(jobs::jobs_dir);
                match jobs::kill_job_in(&dir, id).await {
                    Ok(()) => format!("job {id} killed."),
                    Err(err) => format!("Error: {err}"),
                }
            } else {
                "Usage: /jobs [list | kill <id>]".to_string()
            };
            app.push_transcript(TranscriptItem::System(result));
            app.scroll_to_bottom();
        }
        "/quit" | "/exit" => {
            app.should_quit = true;
        }
        "/history" => {
            let count = rest
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&n| n > 0)
                .unwrap_or(20);
            let history_len = app.history.len();
            let start = history_len.saturating_sub(count);
            let entries = &app.history[start..];
            if entries.is_empty() {
                app.push_transcript(TranscriptItem::System("No input history yet.".to_string()));
            } else {
                let mut lines = Vec::new();
                for (i, entry) in entries.iter().enumerate() {
                    let num = start + i + 1;
                    let display = if entry.chars().count() > 120 {
                        format!("{}...", entry.chars().take(120).collect::<String>())
                    } else {
                        entry.clone()
                    };
                    lines.push(format!("  {num:>4}. {display}"));
                }
                let shown = entries.len();
                let total = app.history.len();
                let msg = format!(
                    "Input history (showing {shown} of {total}):\n{}",
                    lines.join("\n")
                );
                app.push_transcript(TranscriptItem::System(msg));
            }
            app.scroll_to_bottom();
        }
        "/upgrade" => {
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
                    let _ = tx_clone.send(AgentEvent::TurnFinished);
                });
                *active_task = Some(handle);
            }
        }
        "/skills" | "/skill" => {
            if active_task.is_some() || !matches!(app.status, AgentStatus::Idle) {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                return;
            }

            let rest = rest.trim();
            if rest.is_empty() {
                // Open the skill picker modal
                let registry = crate::skills::SkillRegistry::load(&app.workdir);
                let skills = registry.into_vec();
                app.skill_selection = Some(super::state::SkillSelection::new(skills));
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

            let registry = crate::skills::SkillRegistry::load(&app.workdir);
            let skill: &crate::skills::SkillSpec = match registry.get(skill_name) {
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
            app.session
                .set_title_from_prompt_if_default(&format!("Skill: {}", skill.name));
            app.session_dirty = true;

            app.push_transcript(TranscriptItem::User(format!("/skills {}", skill_name)));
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
                guard.run_turn(&llm_prompt, tx_clone).await;
            });
            *active_task = Some(handle);
        }

        other => {
            app.push_transcript(TranscriptItem::Error(format!(
                "Unknown command '{other}'. Type /help for available commands."
            )));
            app.scroll_to_bottom();
        }
    }
}

pub(super) fn apply_model_switch_to_app(app: &mut App, model: &str, outcome: ModelSwitchOutcome) {
    app.model = model.to_string();
    app.session.model = model.to_string();
    app.session_dirty = true;
    app.apply_budgets(outcome.budgets);
    app.context_tokens = outcome.context_tokens;
    app.persist_model_pref(model);

    let win = format_compact_tokens(outcome.budgets.context_window);
    if outcome.exceeds_compact_threshold {
        let cur = format_compact_tokens(outcome.context_tokens);
        let cmp = format_compact_tokens(outcome.budgets.compact_tokens);
        app.show_toast(
            format!("Model: {model} ({win} ctx) — history ({cur}) > {cmp}, will compact next turn"),
            ToastLevel::Warning,
        );
    } else {
        app.show_toast(format!("Model: {model} ({win} ctx)"), ToastLevel::Success);
    }
}

fn parse_context_tokens_arg(raw: &str) -> Result<u64, String> {
    let cleaned = raw.trim().replace(['_', ','], "").to_ascii_lowercase();
    let parsed = if let Some(num) = cleaned.strip_suffix('k') {
        num.parse::<u64>().ok().and_then(|n| n.checked_mul(1_024))
    } else if let Some(num) = cleaned.strip_suffix('m') {
        num.parse::<u64>()
            .ok()
            .and_then(|n| n.checked_mul(1_048_576))
    } else {
        cleaned.parse::<u64>().ok()
    };

    match parsed {
        Some(n) if (MIN_CONTEXT_WINDOW..=MAX_PLAUSIBLE_CONTEXT_WINDOW).contains(&n) => Ok(n),
        Some(n) => Err(format!(
            "Context window {n} is out of range (expected {MIN_CONTEXT_WINDOW}..={MAX_PLAUSIBLE_CONTEXT_WINDOW} tokens)."
        )),
        None => Err(format!(
            "Invalid context window '{raw}'. Expected a token count (e.g. 32768, 32k, 128k, 1m) or 'auto'."
        )),
    }
}
