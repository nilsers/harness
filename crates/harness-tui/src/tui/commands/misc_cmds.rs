//! Misc slash commands: help, debug, icons, auto-approve, jobs, quit.

use tokio::sync::mpsc;

use crate::markdown::IconMode;
use harness_agent::agent::{AgentEvent, AgentHandle};
use harness_agent::debug_log;
use harness_agent::session::TranscriptItem;
use harness_agent::tasks::{TaskList, TaskStore};

use super::super::events::{attach_from_clipboard, attach_image_from_path, ActiveTask};
use super::SLASH_COMMANDS;
use crate::state::{ToastLevel, UiState};

pub(super) fn help_cmd(app: &mut UiState) {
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
        "Shortcuts: Ctrl+V paste image | Ctrl+J/Shift+Enter newline | Ctrl+S sessions | Ctrl+T tasks | Ctrl+E expand/collapse | Ctrl+Y / Cmd+C copy | Shift+Tab plan | Ctrl+A auto | Tab complete"
            .to_string(),
    );
    app.push_transcript(TranscriptItem::System(lines.join("\n")));
    app.scroll_to_bottom();
}

pub(super) async fn tasks_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    let sub = rest.trim().to_ascii_lowercase();
    match sub.as_str() {
        "" => {
            if !app.tasks_enabled {
                app.push_transcript(TranscriptItem::System(
                    "Task tracking is disabled. Run `/tasks on` to enable it.".to_string(),
                ));
                app.scroll_to_bottom();
            } else if app.tasks.is_empty() {
                app.push_transcript(TranscriptItem::System(
                    "No tasks in this session yet.".to_string(),
                ));
                app.scroll_to_bottom();
            } else {
                app.show_tasks_drawer = !app.show_tasks_drawer;
            }
        }
        "show" => {
            if !app.tasks_enabled {
                app.show_toast("Task tracking is disabled (/tasks on)", ToastLevel::Info);
            } else if app.tasks.is_empty() {
                app.show_toast("No tasks in this session yet", ToastLevel::Info);
            } else {
                app.show_tasks_drawer = true;
            }
        }
        "hide" => {
            app.show_tasks_drawer = false;
        }
        "path" => match TaskStore::global().and_then(|s| s.task_path(&app.session.id)) {
            Ok(path) => {
                app.push_transcript(TranscriptItem::System(format!(
                    "Task file: {}",
                    path.display()
                )));
                app.scroll_to_bottom();
            }
            Err(err) => {
                app.push_transcript(TranscriptItem::Error(format!(
                    "Failed to resolve task path: {err:#}"
                )));
                app.scroll_to_bottom();
            }
        },
        "clear" => {
            if active_task.is_some() {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                return;
            }
            agent.clear_tasks().await;
            app.tasks = TaskList::default();
            app.show_tasks_drawer = false;
            app.tasks_bar_area = None;
            app.push_transcript(TranscriptItem::System("Cleared session tasks.".to_string()));
            app.scroll_to_bottom();
        }
        "on" | "off" => {
            if active_task.is_some() {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                return;
            }
            let enabled = sub == "on";
            if let Some(ref store) = app.prefs_store {
                let mut prefs = store.load().unwrap_or_default();
                prefs.tasks_enabled = Some(enabled);
                if let Err(err) = store.save(&prefs) {
                    app.push_transcript(TranscriptItem::Error(format!(
                        "Failed to save task preference: {err:#}"
                    )));
                    app.scroll_to_bottom();
                    return;
                }
            }
            if let Some((sys_text, sys_tokens, ctx_tokens, tasks)) =
                agent.set_tasks_enabled(enabled).await
            {
                app.tasks_enabled = enabled;
                app.system_prompt_text = sys_text;
                app.system_prompt_tokens = sys_tokens;
                app.context_tokens = ctx_tokens;
                app.tasks = tasks;
            }
            if !enabled {
                app.show_tasks_drawer = false;
                app.tasks_bar_area = None;
            }
            let msg = if enabled {
                "Task tracking enabled."
            } else {
                "Task tracking disabled."
            };
            app.show_toast(msg, ToastLevel::Success);
            app.push_transcript(TranscriptItem::System(msg.to_string()));
            app.scroll_to_bottom();
        }
        _ => {
            app.push_transcript(TranscriptItem::Error(
                "Usage: /tasks [on|off|show|hide|clear|path]".to_string(),
            ));
            app.scroll_to_bottom();
        }
    }
}

pub(super) async fn decisions_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    let sub = rest.trim().to_ascii_lowercase();
    match sub.as_str() {
        "" => {
            app.show_decisions_modal = true;
            app.decisions_scroll = 0;
        }
        "print" => {
            app.push_transcript(TranscriptItem::System(app.decisions.to_markdown()));
            app.scroll_to_bottom();
        }
        "path" => match harness_agent::decisions::DecisionStore::global()
            .and_then(|s| s.log_path(&app.session.id))
        {
            Ok(path) => {
                app.push_transcript(TranscriptItem::System(format!(
                    "Decision log file: {}",
                    path.display()
                )));
                app.scroll_to_bottom();
            }
            Err(err) => {
                app.push_transcript(TranscriptItem::Error(format!(
                    "Failed to resolve decision log path: {err:#}"
                )));
                app.scroll_to_bottom();
            }
        },
        "on" | "off" => {
            if active_task.is_some() {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                return;
            }
            let enabled = sub == "on";
            if let Some((sys_text, sys_tokens, ctx_tokens, decisions)) =
                agent.set_decisions_enabled(enabled).await
            {
                app.decisions_enabled = enabled;
                app.system_prompt_text = sys_text;
                app.system_prompt_tokens = sys_tokens;
                app.context_tokens = ctx_tokens;
                app.decisions = decisions;
            }
            let msg = if enabled {
                "Decision logging enabled."
            } else {
                "Decision logging disabled."
            };
            app.show_toast(msg, ToastLevel::Success);
            app.push_transcript(TranscriptItem::System(msg.to_string()));
            app.scroll_to_bottom();
        }
        _ => {
            app.push_transcript(TranscriptItem::Error(
                "Usage: /decisions [print|on|off|path]".to_string(),
            ));
            app.scroll_to_bottom();
        }
    }
}
pub(super) async fn mcp_cmd(
    app: &mut UiState,
    rest: &str,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
) {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        let inv = app.mcp_inventory().await;
        let active_sign_in = app.pending_mcp_auth.as_ref().map(|p| p.server_name.clone());
        app.mcp_selection = Some(crate::state::McpSelection::new(inv, active_sign_in));
        return;
    }

    let (sub, sub_rest) = trimmed
        .split_once(char::is_whitespace)
        .unwrap_or((trimmed, ""));
    let sub_lower = sub.to_ascii_lowercase();
    let sub_arg = sub_rest.trim();

    match sub_lower.as_str() {
        "list" => {
            let mut show_tools = false;
            let mut server_filter: Option<&str> = None;
            for tok in sub_arg.split_whitespace() {
                if tok == "--tools" {
                    show_tools = true;
                } else if server_filter.is_none() {
                    server_filter = Some(tok);
                }
            }
            let inv = app.mcp_inventory().await;
            let mut output = harness_agent::mcp::format_mcp_inventory(
                &inv,
                harness_agent::mcp::McpListFormatOptions {
                    cli_mode: false,
                    show_tools,
                    server_filter,
                },
            );
            if let Some(ref pending) = app.pending_mcp_auth {
                output.push_str(&format!(
                    "\n  Active sign-in: '{}' (paste redirect URL, `/mcp callback <url>`, or `/mcp cancel`)",
                    pending.server_name
                ));
            }
            app.push_transcript(TranscriptItem::System(output));
            app.scroll_to_bottom();
        }
        "inspect" | "show" => {
            if sub_arg.is_empty() {
                app.push_transcript(TranscriptItem::Error(
                    "Usage: /mcp inspect <server-name>".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            }
            let inv = app.mcp_inventory().await;
            let output = harness_agent::mcp::format_mcp_inventory(
                &inv,
                harness_agent::mcp::McpListFormatOptions {
                    cli_mode: false,
                    show_tools: true,
                    server_filter: Some(sub_arg),
                },
            );
            app.push_transcript(TranscriptItem::System(output));
            app.scroll_to_bottom();
        }
        "login" => {
            let mut open_browser = true;
            let mut name_opt: Option<&str> = None;
            for tok in sub_arg.split_whitespace() {
                if tok == "--no-browser" {
                    open_browser = false;
                } else if name_opt.is_none() {
                    name_opt = Some(tok);
                }
            }
            let Some(server_name) = name_opt.filter(|s| !s.is_empty()) else {
                app.push_transcript(TranscriptItem::Error(
                    "Usage: /mcp login <server-name> [--no-browser]".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            };
            crate::mcp_commands::start_mcp_login(app, server_name, open_browser, event_tx);
        }
        "logout" => {
            if sub_arg.is_empty() {
                app.push_transcript(TranscriptItem::Error(
                    "Usage: /mcp logout <server-name>".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            }
            let Some(ref mgr) = app.mcp.clone() else {
                app.push_transcript(TranscriptItem::Error(
                    "MCP manager is not initialized.".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            };
            match mgr.logout_server(sub_arg).await {
                Ok(true) => {
                    let msg = format!("Signed out of MCP server '{sub_arg}'.");
                    app.push_transcript(TranscriptItem::System(msg.clone()));
                    app.show_toast(msg, ToastLevel::Info);
                }
                Ok(false) => {
                    let msg = format!("No stored OAuth credentials for MCP server '{sub_arg}'.");
                    app.push_transcript(TranscriptItem::System(msg.clone()));
                    app.show_toast(msg, ToastLevel::Info);
                }
                Err(err) => {
                    app.push_transcript(TranscriptItem::Error(format!("{err:#}")));
                }
            }
            app.scroll_to_bottom();
        }
        "trust" => {
            if sub_arg.is_empty() {
                app.push_transcript(TranscriptItem::Error(
                    "Usage: /mcp trust <server-name>".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            }
            let Some(ref mgr) = app.mcp.clone() else {
                app.push_transcript(TranscriptItem::Error(
                    "MCP manager is not initialized.".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            };
            match mgr.trust_server(sub_arg).await {
                Ok(tool_count) => {
                    let msg =
                        format!("Trusted MCP server '{sub_arg}' ({tool_count} tools available).");
                    app.push_transcript(TranscriptItem::System(msg.clone()));
                    app.show_toast(msg, ToastLevel::Info);
                }
                Err(err) => {
                    app.push_transcript(TranscriptItem::Error(format!("{err:#}")));
                }
            }
            app.scroll_to_bottom();
        }
        "untrust" => {
            if sub_arg.is_empty() {
                app.push_transcript(TranscriptItem::Error(
                    "Usage: /mcp untrust <server-name>".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            }
            let Some(ref mgr) = app.mcp.clone() else {
                app.push_transcript(TranscriptItem::Error(
                    "MCP manager is not initialized.".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            };
            match mgr.untrust_server(sub_arg).await {
                Ok(true) => {
                    let msg = format!(
                        "Removed trust for MCP server '{sub_arg}' — it will not launch automatically until trusted again."
                    );
                    app.push_transcript(TranscriptItem::System(msg.clone()));
                    app.show_toast(msg, ToastLevel::Info);
                }
                Ok(false) => {
                    let msg = format!("No stored trust record for MCP server '{sub_arg}'.");
                    app.push_transcript(TranscriptItem::System(msg.clone()));
                    app.show_toast(msg, ToastLevel::Info);
                }
                Err(err) => {
                    app.push_transcript(TranscriptItem::Error(format!("{err:#}")));
                }
            }
            app.scroll_to_bottom();
        }
        "reconnect" => {
            if sub_arg.is_empty() {
                app.push_transcript(TranscriptItem::Error(
                    "Usage: /mcp reconnect <server-name>".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            }
            let Some(ref mgr) = app.mcp.clone() else {
                app.push_transcript(TranscriptItem::Error(
                    "MCP manager is not initialized.".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            };
            match mgr.reconnect_server(sub_arg).await {
                Ok(tool_count) => {
                    let msg = format!(
                        "Reconnected MCP server '{sub_arg}' ({tool_count} tools available)."
                    );
                    app.push_transcript(TranscriptItem::System(msg.clone()));
                    app.show_toast(msg, ToastLevel::Success);
                }
                Err(err) => {
                    app.push_transcript(TranscriptItem::Error(format!("{err:#}")));
                }
            }
            app.scroll_to_bottom();
        }
        "callback" => {
            if sub_arg.is_empty() {
                app.push_transcript(TranscriptItem::Error(
                    "Usage: /mcp callback <redirect-url>".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            }
            let (server_name, tx_opt) = match app.pending_mcp_auth.as_ref() {
                Some(pending) => (pending.server_name.clone(), pending.paste_tx.clone()),
                None => {
                    app.push_transcript(TranscriptItem::Error(
                        "No MCP OAuth sign-in is currently waiting for a callback.".to_string(),
                    ));
                    app.scroll_to_bottom();
                    return;
                }
            };
            if let Some(tx) = tx_opt {
                if tx.send(sub_arg.to_string()).is_ok() {
                    app.push_transcript(TranscriptItem::System(format!(
                        "Submitted OAuth callback URL for '{server_name}'…"
                    )));
                } else {
                    app.push_transcript(TranscriptItem::Error(
                        "The active MCP OAuth sign-in is no longer waiting for a callback."
                            .to_string(),
                    ));
                }
            } else {
                app.push_transcript(TranscriptItem::Error(
                    "The active MCP OAuth sign-in is no longer waiting for a callback.".to_string(),
                ));
            }
            app.scroll_to_bottom();
        }
        "cancel" => {
            if let Some(mut pending) = app.pending_mcp_auth.take() {
                if let Some(tx) = pending.cancel_tx.take() {
                    let _ = tx.send(());
                }
                app.push_transcript(TranscriptItem::System(format!(
                    "Cancelling OAuth sign-in for '{}'…",
                    pending.server_name
                )));
            } else {
                app.push_transcript(TranscriptItem::System(
                    "No active MCP OAuth sign-in to cancel.".to_string(),
                ));
            }
            app.scroll_to_bottom();
        }
        _ => {
            app.push_transcript(TranscriptItem::Error(
                "Usage: /mcp [list [<name>|--tools] | inspect <name> | login <name> [--no-browser] | logout <name> | trust <name> | untrust <name> | reconnect <name> | callback <url> | cancel]"
                    .to_string(),
            ));
            app.scroll_to_bottom();
        }
    }
}

pub(super) fn debug_cmd(app: &mut UiState, rest: &str) {
    let arg = rest.trim();
    if arg.eq_ignore_ascii_case("status") {
        let msg = if let Some(path) = debug_log::log_path() {
            format!("Debug mode ON — logging to {}", path.display())
        } else {
            "Debug mode OFF (default log directory: ~/.harness/logs/). Use `/debug on` or `/debug <path>`."
                .to_string()
        };
        app.push_transcript(TranscriptItem::System(msg));
        app.scroll_to_bottom();
        return;
    }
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
                let prev_path = debug_log::log_path();
                debug_log::disable();
                app.debug_mode = false;
                let msg = match prev_path {
                    Some(p) => format!("Debug mode OFF (last log: {}).", p.display()),
                    None => "Debug mode OFF.".to_string(),
                };
                app.push_transcript(TranscriptItem::System(msg));
                app.scroll_to_bottom();
                app.show_toast("Debug mode OFF", ToastLevel::Info);
            } else {
                app.push_transcript(TranscriptItem::System(
                    "Debug mode is OFF (logs are stored in ~/.harness/logs/). Use `/debug on` to enable."
                        .to_string(),
                ));
                app.scroll_to_bottom();
                app.show_toast("Debug mode is already OFF", ToastLevel::Info);
            }
        }
    }
}
pub(super) fn vim_cmd(app: &mut UiState, rest: &str) {
    let arg = rest.trim();
    let enabled = match arg {
        "" | "on" | "true" => true,
        "off" | "false" => false,
        other => {
            app.push_transcript(TranscriptItem::Error(format!(
                "Unknown argument '{other}' (use `/vim on` or `/vim off`)."
            )));
            app.scroll_to_bottom();
            return;
        }
    };
    app.vim_mode = if enabled {
        Some(crate::state::VimMode::Insert)
    } else {
        None
    };
    if let Some(ref store) = app.prefs_store {
        let mut prefs = store.load().unwrap_or_default();
        prefs.vim_mode = Some(enabled);
        let _ = store.save(&prefs);
    }
    let msg = if enabled {
        "Vim mode ON (Esc for normal mode, /vim off to disable)".to_string()
    } else {
        "Vim mode OFF".to_string()
    };
    app.push_transcript(TranscriptItem::System(msg.clone()));
    app.scroll_to_bottom();
    app.show_toast(msg, ToastLevel::Info);
}

pub(super) fn mouse_cmd(app: &mut UiState, rest: &str) {
    let arg = rest.trim().to_ascii_lowercase();
    let enabled = match arg.as_str() {
        "" => !app.mouse_capture,
        "on" | "true" => true,
        "off" | "false" => false,
        other => {
            app.push_transcript(TranscriptItem::Error(format!(
                "Unknown argument '{other}' (use `/mouse on` or `/mouse off`)."
            )));
            app.scroll_to_bottom();
            return;
        }
    };
    app.mouse_capture = enabled;
    if !enabled {
        app.selection = None;
    }
    let msg = if enabled {
        "Mouse capture ON (click/drag/scroll in harness)".to_string()
    } else {
        "Mouse capture OFF (terminal handles selection/copy natively; use PgUp/PgDn to scroll)"
            .to_string()
    };
    app.push_transcript(TranscriptItem::System(msg.clone()));
    app.scroll_to_bottom();
    app.show_toast(msg, ToastLevel::Info);
}

pub(super) fn icons_cmd(app: &mut UiState, rest: &str) {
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

pub(crate) fn theme_cmd(app: &mut UiState, rest: &str) {
    let arg = rest.trim();
    if arg.is_empty() {
        app.push_transcript(TranscriptItem::System(format!(
            "Current theme: {} (use `/theme auto`, `/theme dark`, `/theme light`, or `/theme ansi` to switch).",
            app.theme
        )));
        app.scroll_to_bottom();
    } else if arg.eq_ignore_ascii_case("auto") {
        let theme = crate::theme::resolve_auto_theme();
        app.theme = theme;
        if let Some(ref store) = app.prefs_store {
            let mut prefs = store.load().unwrap_or_default();
            prefs.theme = None;
            let _ = store.save(&prefs);
        }
        let msg = format!("Theme set to auto ({theme}).");
        app.push_transcript(TranscriptItem::System(msg.clone()));
        app.scroll_to_bottom();
        app.show_toast(msg, ToastLevel::Info);
    } else {
        match arg.parse::<crate::theme::Theme>() {
            Ok(theme) => {
                app.theme = theme;
                if let Some(ref store) = app.prefs_store {
                    let mut prefs = store.load().unwrap_or_default();
                    prefs.theme = Some(theme);
                    let _ = store.save(&prefs);
                }
                let msg = format!("Theme set to {theme}.");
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
pub(super) fn auto_cmd(app: &mut UiState) {
    app.toggle_auto_approve();
}
pub(super) fn yolo_cmd(app: &mut UiState, rest: &str) {
    let arg = rest.trim().to_ascii_lowercase();
    let enable = match arg.as_str() {
        "" | "on" | "1" | "true" => true,
        "off" | "0" | "false" => false,
        _ => {
            app.push_transcript(TranscriptItem::Error(format!(
                "Unknown /yolo argument '{arg}'. Use `/yolo [on|off]`."
            )));
            app.scroll_to_bottom();
            return;
        }
    };
    if enable {
        app.mode = harness_agent::agent::ExecutionMode::Yolo;
        app.sync_mode();
        let msg = "Mode: YOLO (no guardrails — all commands execute automatically)";
        app.push_transcript(TranscriptItem::System(msg.to_string()));
        app.scroll_to_bottom();
        app.show_toast(msg, ToastLevel::Warning);
    } else {
        app.mode = harness_agent::agent::ExecutionMode::Auto;
        app.sync_mode();
        let msg = "Mode: AUTO (guardrails active — high-risk commands prompt)";
        app.push_transcript(TranscriptItem::System(msg.to_string()));
        app.scroll_to_bottom();
        app.show_toast(msg, ToastLevel::Info);
    }
}
pub(super) async fn jobs_cmd(app: &mut UiState, rest: &str) {
    use harness_agent::tool::jobs;
    let arg = rest.trim();
    let result = if arg.is_empty() || arg == "list" {
        let dir = app.jobs_dir.clone().unwrap_or_else(jobs::jobs_dir);
        let raw_jobs = jobs::list_jobs_raw_in(&dir);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        let mut jobs = Vec::with_capacity(raw_jobs.len());
        for job in raw_jobs {
            if job.state.is_running() {
                let settled = jobs::refresh_job_meta_settled_async(&dir, job, deadline).await;
                jobs.push(settled);
            } else {
                jobs.push(job);
            }
        }
        let list = jobs::format_list(&jobs);
        if list.is_empty() {
            "No background jobs.".to_string()
        } else {
            list
        }
    } else if let Some(id) = arg
        .strip_prefix("log ")
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        let dir = app.jobs_dir.clone().unwrap_or_else(jobs::jobs_dir);
        let out = jobs::read_job_log_in(&dir, id, 4096).await;
        if out.is_empty() {
            format!("job {id} has no log output yet.")
        } else {
            out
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
pub(super) fn quit_cmd(app: &mut UiState) {
    app.should_quit = true;
}

pub(super) fn notify_cmd(app: &mut UiState, rest: &str) {
    let arg = rest.trim().to_ascii_lowercase();
    let mode = match arg.as_str() {
        "" | "bell" => harness_agent::prefs::NotifyMode::Bell,
        "system" => harness_agent::prefs::NotifyMode::System,
        "off" => harness_agent::prefs::NotifyMode::Off,
        other => {
            app.push_transcript(TranscriptItem::Error(format!(
                "Unknown argument '{other}' (use /notify bell, /notify system, or /notify off)."
            )));
            app.scroll_to_bottom();
            return;
        }
    };
    app.notify_mode = mode;
    if let Some(ref store) = app.prefs_store {
        let mut prefs = store.load().unwrap_or_default();
        prefs.notify = Some(mode);
        let _ = store.save(&prefs);
    }
    let msg = match mode {
        harness_agent::prefs::NotifyMode::Bell => {
            "Turn notifications: terminal bell after turns longer than 30 s".to_string()
        }
        harness_agent::prefs::NotifyMode::System => {
            "Turn notifications: system notification after turns longer than 30 s".to_string()
        }
        harness_agent::prefs::NotifyMode::Off => "Turn notifications: off".to_string(),
    };
    app.push_transcript(TranscriptItem::System(msg.clone()));
    app.scroll_to_bottom();
    app.show_toast(msg, ToastLevel::Info);
}

pub(super) fn image_cmd(app: &mut UiState, rest: &str) {
    let trimmed = rest.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("list") {
        if app.pending_images.is_empty() {
            app.push_transcript(TranscriptItem::System(
                "No pending images. Use `Ctrl+V`, `/image paste`, or `/image <path>` to attach."
                    .to_string(),
            ));
        } else {
            let mut lines = vec![format!("Pending images ({}):", app.pending_images.len())];
            for (idx, img) in app.pending_images.iter().enumerate() {
                lines.push(format!("  [{}] {}", idx + 1, img.format_badge()));
            }
            app.push_transcript(TranscriptItem::System(lines.join("\n")));
        }
        app.scroll_to_bottom();
        return;
    }
    if trimmed.eq_ignore_ascii_case("paste") {
        attach_from_clipboard(app);
        return;
    }
    if trimmed.eq_ignore_ascii_case("clear") {
        let count = app.pending_images.len();
        app.pending_images.clear();
        app.show_toast(
            format!("Cleared {count} attached image(s)"),
            ToastLevel::Info,
        );
        return;
    }
    if let Some(arg) = trimmed
        .strip_prefix("rm ")
        .or_else(|| trimmed.strip_prefix("remove "))
    {
        match arg.trim().parse::<usize>() {
            Ok(n) if n >= 1 && n <= app.pending_images.len() => {
                let removed = app.pending_images.remove(n - 1);
                app.show_toast(format!("Removed {}", removed.label), ToastLevel::Info);
            }
            _ => {
                app.push_transcript(TranscriptItem::Error(format!(
                    "Invalid image index '{}'. Use `/image list` to see 1-based indices.",
                    arg.trim()
                )));
                app.scroll_to_bottom();
            }
        }
        return;
    }
    if let Err(err) = attach_image_from_path(app, trimmed) {
        app.push_transcript(TranscriptItem::Error(format!(
            "Failed to attach image '{trimmed}': {err}"
        )));
        app.scroll_to_bottom();
    }
}

fn _end_of_misc_cmds() {}
