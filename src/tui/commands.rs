use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;

use crate::agent::{Agent, AgentEvent, ExecutionMode};
use crate::config::ReasoningEffort;
use crate::debug_log;
use crate::llm::LlmClient;
use crate::session::{Session, TranscriptItem};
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
            let help = "Commands:\n  /plan [on|off|<task>]  — Enter/exit Plan Mode (read-only research)\n  /execute [notes]     — Exit Plan Mode and implement the plan\n  /goal <objective>    — Run autonomous goal mode\n  /debug [on|off|<path>] — Toggle verbose debug logging to a file\n  /sessions            — Toggle recent sessions sidebar (Ctrl+S)\n  /resume [id]         — List or resume saved sessions\n  /new                 — Start a new session\n  /rename <title>      — Rename current session\n  /clear               — Clear conversation history\n  /compact             — Compact conversation history\n  /copy [code|tool|all]— Copy response, code block, tool output, or transcript\n  /auto                — Toggle auto-approve (Ctrl+A)\n  /stats               — Show message count and token usage\n  /quit, /exit         — Quit harness\nShortcuts: Shift+Enter newline | Ctrl+S sessions | Ctrl+E expand/collapse | Ctrl+Y copy | Tab complete".to_string();
            app.push_transcript(TranscriptItem::System(help));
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
                let mut guard = agent.lock().await;
                if app.mode == ExecutionMode::Plan {
                    guard.enter_plan_mode();
                } else {
                    guard.exit_plan_mode();
                }
            } else if rest.eq_ignore_ascii_case("on") {
                app.enter_plan_mode();
                agent.lock().await.enter_plan_mode();
            } else if rest.eq_ignore_ascii_case("off") {
                if app.mode == ExecutionMode::Plan {
                    app.exit_plan_mode();
                    agent.lock().await.exit_plan_mode();
                } else {
                    app.transcript.push(TranscriptItem::Error(
                        "Not in Plan Mode. Use /plan <task> to enter Plan Mode.".to_string(),
                    ));
                    app.scroll_to_bottom();
                }
            } else {
                app.enter_plan_mode();
                agent.lock().await.enter_plan_mode();
                app.transcript
                    .push(TranscriptItem::User(format!("/plan {rest}")));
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
                app.transcript.push(TranscriptItem::Error(
                    "Not in Plan Mode. Use /plan <task> to create a plan first.".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            }
            let notes = if rest.trim().is_empty() {
                None
            } else {
                Some(rest.trim().to_string())
            };
            let prompt = crate::plan::build_execute_plan_prompt(notes.as_deref());
            app.exit_plan_mode();
            agent.lock().await.exit_plan_mode();
            app.transcript
                .push(TranscriptItem::User(format!("/execute {}", rest.trim())));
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
                app.transcript.push(TranscriptItem::Error(
                    "Usage: /goal <objective>".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            }
            if app.mode == ExecutionMode::Plan {
                app.exit_plan_mode();
                agent.lock().await.exit_plan_mode();
            }
            let objective = rest.to_string();
            app.session
                .set_title_from_prompt_if_default(&format!("Goal: {objective}"));
            app.session_dirty = true;
            app.transcript
                .push(TranscriptItem::User(format!("/goal {objective}")));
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
            let target = rest.trim();
            if !target.is_empty() {
                agent.lock().await.set_model(target.to_string());
                app.model = target.to_string();
                app.session.model = target.to_string();
                app.session_dirty = true;
                app.persist_model_pref(target);
                app.show_toast(format!("Model: {target}"), ToastLevel::Success);
                return;
            }
            let result = agent.lock().await.list_models().await;
            match result {
                Ok(mut models) => {
                    if !models.contains(&app.model) {
                        models.insert(0, app.model.clone());
                    }
                    app.model_selection = Some(ModelSelection::new(models, app.model.clone()));
                }
                Err(err) => {
                    app.push_transcript(TranscriptItem::Error(format!(
                        "Failed to fetch models: {err:#}"
                    )));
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
                app.transcript.push(TranscriptItem::Error(
                    "Session storage is unavailable.".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            };
            if rest.is_empty() {
                match store.list() {
                    Ok(list) => {
                        if list.is_empty() {
                            app.transcript.push(TranscriptItem::Error(
                                "No saved sessions found.".to_string(),
                            ));
                        } else {
                            app.session_selection =
                                Some(SessionSelection::new(list, app.session.id.clone()));
                        }
                    }
                    Err(err) => {
                        app.transcript
                            .push(TranscriptItem::Error(format!("{err:#}")));
                    }
                }
                app.scroll_to_bottom();
                return;
            }
            match store.load(rest) {
                Ok(loaded) => {
                    let mut guard = agent.lock().await;
                    guard.load_messages(loaded.messages.clone());
                    guard.set_cumulative_tokens(loaded.usage.total_tokens);
                    drop(guard);
                    app.apply_loaded_session(loaded);
                }
                Err(err) => {
                    app.transcript
                        .push(TranscriptItem::Error(format!("{err:#}")));
                    app.scroll_to_bottom();
                }
            }
        }
        "/new" => {
            agent.lock().await.clear_history();
            app.session = Session::new(app.model.clone(), app.workdir.clone());
            app.session_dirty = false;
            app.transcript.clear();
            app.transcript_timestamps.clear();
            app.scroll_to_bottom();
            app.prompt_tokens = 0;
            app.completion_tokens = 0;
            app.total_tokens = 0;
            app.push_transcript(TranscriptItem::System(format!(
                "Started new session {}.",
                app.session.id
            )));
        }
        "/rename" => {
            if rest.is_empty() {
                app.transcript.push(TranscriptItem::Error(
                    "Usage: /rename <new title>".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            }
            app.session.title = rest.to_string();
            app.session_dirty = true;
            let snapshot = agent.lock().await.messages().to_vec();
            app.persist_session(snapshot);
            app.transcript.push(TranscriptItem::System(format!(
                "Renamed session {} to \"{}\".",
                app.session.id, app.session.title
            )));
            app.scroll_to_bottom();
        }
        "/clear" => {
            agent.lock().await.clear_history();
            app.transcript.clear();
            app.transcript_timestamps.clear();
            app.scroll_to_bottom();
            app.push_transcript(TranscriptItem::System("Conversation cleared.".to_string()));
        }
        "/compact" => {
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
            let msg_count = agent.lock().await.message_count();
            let stats = format!(
                "Messages in context: {msg_count}\n\
                 Tokens — prompt: {}, completion: {}, total: {}",
                app.prompt_tokens, app.completion_tokens, app.total_tokens
            );
            app.transcript.push(TranscriptItem::System(stats));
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
                    let display = if entry.len() > 120 {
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
            let install = rest.trim().eq_ignore_ascii_case("--install");
            if install {
                if app.upgrade_pending {
                    app.push_transcript(TranscriptItem::Error(
                        "Upgrade already in progress.".to_string(),
                    ));
                    app.scroll_to_bottom();
                    return;
                }
                app.upgrade_pending = true;
                app.push_transcript(TranscriptItem::System(
                    "Downloading and installing update…".to_string(),
                ));
                app.scroll_to_bottom();
                let tx_clone = event_tx.clone();
                let handle = tokio::spawn(async move {
                    let result = crate::upgrade::run_upgrade(false, None, false).await;
                    match result {
                        Ok(crate::upgrade::UpgradeOutcome::Upgraded { from, to, .. }) => {
                            let _ = tx_clone.send(AgentEvent::Message(format!(
                                "Upgraded from v{from} to v{to}. Relaunching…",
                            )));
                            let _ = tx_clone.send(AgentEvent::TurnFinished);
                            tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;
                            let _ = crate::upgrade::self_relaunch();
                        }
                        Ok(crate::upgrade::UpgradeOutcome::AlreadyUpToDate {
                            current,
                            latest: _,
                        }) => {
                            let _ = tx_clone.send(AgentEvent::Message(format!(
                                "You are up to date — v{current} is the latest.",
                            )));
                            let _ = tx_clone.send(AgentEvent::TurnFinished);
                        }
                        Ok(crate::upgrade::UpgradeOutcome::UpdateAvailable { current, latest }) => {
                            let _ = tx_clone.send(AgentEvent::Message(format!(
                                "Update available: v{latest} (current v{current}).",
                            )));
                            let _ = tx_clone.send(AgentEvent::TurnFinished);
                        }
                        Err(err) => {
                            let _ = tx_clone
                                .send(AgentEvent::Error(format!("Upgrade failed: {err:#}",)));
                            let _ = tx_clone.send(AgentEvent::TurnFinished);
                        }
                    }
                });
                *active_task = Some(handle);
            } else {
                app.set_status(AgentStatus::Thinking);
                let tx_clone = event_tx.clone();
                let handle = tokio::spawn(async move {
                    let result = fetch_latest_version(4).await;
                    match result {
                        Ok(latest) => {
                            let current = crate::upgrade::SemVer::current();
                            if latest > current {
                                let _ = tx_clone.send(AgentEvent::Message(format!(
                                    "Update available: v{latest} (current v{current}).
Run `/upgrade --install` or `harness upgrade` to install.",
                                )));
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
        other => {
            app.transcript.push(TranscriptItem::Error(format!(
                "Unknown command '{other}'. Type /help for available commands."
            )));
            app.scroll_to_bottom();
        }
    }
}
