use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;

use crate::agent::{Agent, AgentEvent, ExecutionMode};
use crate::llm::LlmClient;
use crate::session::{Session, TranscriptItem};

use super::clipboard::CopyTarget;
use super::state::{AgentStatus, App, SessionSelection};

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
            let help = "Commands:\n  /plan [on|off|<task>]  — Enter/exit Plan Mode (read-only research)\n  /execute [notes]     — Exit Plan Mode and implement the plan\n  /goal <objective>    — Run autonomous goal mode\n  /resume              — List and resume saved sessions\n  /resume <id>         — Resume a specific session\n  /new                 — Start a new session\n  /rename <title>      — Rename current session\n  /clear               — Clear conversation history\n  /compact             — Compact conversation history\n  /copy [tool|all]     — Copy output to clipboard\n  /auto                — Toggle auto-approve (Ctrl+A)\n  /stats               — Show message count and token usage\n  /quit, /exit         — Quit harness".to_string();
            app.transcript.push(TranscriptItem::System(help));
            app.scroll_to_bottom();
        }
        "/copy" => {
            let target = match rest.trim().to_ascii_lowercase().as_str() {
                "all" => CopyTarget::All,
                "tool" => CopyTarget::LastTool,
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
                app.status = AgentStatus::Thinking;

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
            app.status = AgentStatus::Thinking;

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
            app.status = AgentStatus::Thinking;

            let max_goal_iterations = app.max_goal_iterations;
            let compact_threshold = app.compact_threshold;
            let agent_clone = Arc::clone(agent);
            let tx_clone = event_tx.clone();
            let handle = tokio::spawn(async move {
                let mut guard = agent_clone.lock().await;
                let _ = guard
                    .run_goal(
                        &objective,
                        None,
                        max_goal_iterations,
                        compact_threshold,
                        tx_clone,
                    )
                    .await;
            });
            *active_task = Some(handle);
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
            app.scroll_to_bottom();
            app.prompt_tokens = 0;
            app.completion_tokens = 0;
            app.total_tokens = 0;
            app.transcript.push(TranscriptItem::System(format!(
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
            app.scroll_to_bottom();
            app.transcript
                .push(TranscriptItem::System("Conversation cleared.".to_string()));
        }
        "/compact" => {
            app.status = AgentStatus::Thinking;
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
        other => {
            app.transcript.push(TranscriptItem::Error(format!(
                "Unknown command '{other}'. Type /help for available commands."
            )));
            app.scroll_to_bottom();
        }
    }
}
