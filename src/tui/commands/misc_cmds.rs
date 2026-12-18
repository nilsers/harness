//! Misc slash commands: help, debug, icons, auto-approve, jobs, quit.

use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

use crate::agent::AgentEvent;
use crate::debug_log;
use crate::markdown::IconMode;
use crate::mcp::oauth::DEFAULT_CALLBACK_TIMEOUT;
use crate::session::TranscriptItem;

use super::super::state::{App, PendingMcpAuth, ToastLevel};
use super::SLASH_COMMANDS;

pub(super) fn help_cmd(app: &mut App) {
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
        "Shortcuts: Ctrl+J/Shift+Enter newline | Ctrl+S sessions | Ctrl+E expand/collapse | Ctrl+Y / Cmd+C copy | Shift+Tab plan | Ctrl+A auto | Tab complete"
            .to_string(),
    );
    app.push_transcript(TranscriptItem::System(lines.join("\n")));
    app.scroll_to_bottom();
}
pub(super) async fn mcp_cmd(
    app: &mut App,
    rest: &str,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
) {
    let trimmed = rest.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("list") {
        let reports = app.mcp_reports().await;
        if reports.is_empty() {
            app.push_transcript(TranscriptItem::System(
                "No MCP servers configured. Add entries to ~/.harness/mcp.json or .harness/mcp.json."
                    .to_string(),
            ));
            app.scroll_to_bottom();
            return;
        }
        let mut lines = vec!["MCP servers:".to_string()];
        let mut sign_in_count = 0usize;
        let mut awaiting_trust = false;
        for report in &reports {
            if report.awaiting_trust {
                awaiting_trust = true;
            }
            if report.needs_sign_in {
                sign_in_count += 1;
            }
            let mut flags = Vec::new();
            if report.requires_approval {
                flags.push("requires-approval");
            }
            if report.read_only {
                flags.push("read-only");
            }
            if report.awaiting_trust {
                flags.push("awaiting-trust");
            }
            let flag_suffix = if flags.is_empty() {
                String::new()
            } else {
                format!(" ({})", flags.join(", "))
            };
            lines.push(format!(
                "  {} — {}{flag_suffix}",
                report.name, report.status
            ));
            for tool in &report.tools {
                lines.push(format!("    {tool}"));
            }
        }
        if sign_in_count > 0 {
            lines.push(
                "  Tip: use `/mcp login <name>` (or `harness mcp login <name>`) to sign in."
                    .to_string(),
            );
        }
        if awaiting_trust {
            lines.push(
                "  Tip: use `/mcp trust <name>` to allow a project-scope server to launch."
                    .to_string(),
            );
        }
        if let Some(ref pending) = app.pending_mcp_auth {
            lines.push(format!(
                "  Active sign-in: '{}' (paste redirect URL, `/mcp callback <url>`, or `/mcp cancel`)",
                pending.server_name
            ));
        }
        app.push_transcript(TranscriptItem::System(lines.join("\n")));
        app.scroll_to_bottom();
        return;
    }

    let (sub, sub_rest) = trimmed
        .split_once(char::is_whitespace)
        .unwrap_or((trimmed, ""));
    let sub_lower = sub.to_ascii_lowercase();
    let sub_arg = sub_rest.trim();

    match sub_lower.as_str() {
        "login" => {
            let Some(ref mgr) = app.mcp.clone() else {
                app.push_transcript(TranscriptItem::Error(
                    "MCP manager is not initialized.".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            };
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
            if let Some(ref pending) = app.pending_mcp_auth {
                app.push_transcript(TranscriptItem::Error(format!(
                    "Already signing in to '{}'. Complete it or run `/mcp cancel` first.",
                    pending.server_name
                )));
                app.scroll_to_bottom();
                return;
            }

            let name_owned = server_name.to_string();
            let (paste_tx, paste_rx) = oneshot::channel::<String>();
            let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
            let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<String>();

            app.pending_mcp_auth = Some(PendingMcpAuth {
                server_name: name_owned.clone(),
                paste_tx: Some(paste_tx),
                cancel_tx: Some(cancel_tx),
            });
            app.push_transcript(TranscriptItem::System(format!(
                "Signing in to '{name_owned}'… open your browser (or paste the redirect URL here; `/mcp cancel` to abort)."
            )));
            app.scroll_to_bottom();

            let progress_event_tx = event_tx.clone();
            tokio::spawn(async move {
                while let Some(msg) = progress_rx.recv().await {
                    let _ = progress_event_tx.send(AgentEvent::Message(msg));
                }
            });

            let mgr_clone = Arc::clone(mgr);
            let done_tx = event_tx.clone();
            tokio::spawn(async move {
                let res = mgr_clone
                    .login_server(
                        &name_owned,
                        open_browser,
                        DEFAULT_CALLBACK_TIMEOUT,
                        Some(progress_tx),
                        Some(paste_rx),
                        Some(cancel_rx),
                    )
                    .await
                    .map_err(|e| format!("{e:#}"));
                let _ = done_tx.send(AgentEvent::McpAuthFinished {
                    name: name_owned,
                    result: res,
                });
            });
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
            match mgr.untrust_server(sub_arg) {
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
        "callback" => {
            if sub_arg.is_empty() {
                app.push_transcript(TranscriptItem::Error(
                    "Usage: /mcp callback <redirect-url>".to_string(),
                ));
                app.scroll_to_bottom();
                return;
            }
            let (server_name, tx_opt) = match app.pending_mcp_auth.as_mut() {
                Some(pending) => (pending.server_name.clone(), pending.paste_tx.take()),
                None => {
                    app.push_transcript(TranscriptItem::Error(
                        "No MCP OAuth sign-in is currently waiting for a callback.".to_string(),
                    ));
                    app.scroll_to_bottom();
                    return;
                }
            };
            if let Some(tx) = tx_opt {
                let _ = tx.send(sub_arg.to_string());
                app.push_transcript(TranscriptItem::System(format!(
                    "Submitted OAuth callback URL for '{server_name}'…"
                )));
            } else {
                app.push_transcript(TranscriptItem::Error(
                    "Callback URL was already submitted for the active sign-in.".to_string(),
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
                "Usage: /mcp [list | login <name> [--no-browser] | logout <name> | trust <name> | untrust <name> | callback <url> | cancel]"
                    .to_string(),
            ));
            app.scroll_to_bottom();
        }
    }
}

pub(super) fn debug_cmd(app: &mut App, rest: &str) {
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
pub(super) fn vim_cmd(app: &mut App, rest: &str) {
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
        Some(crate::tui::state::VimMode::Insert)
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

pub(super) fn icons_cmd(app: &mut App, rest: &str) {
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

pub(crate) fn theme_cmd(app: &mut App, rest: &str) {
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
pub(super) fn auto_cmd(app: &mut App) {
    app.toggle_auto_approve();
}
pub(super) fn yolo_cmd(app: &mut App, rest: &str) {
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
        app.mode = crate::agent::ExecutionMode::Yolo;
        app.shared_mode.set(app.mode);
        let msg = "Mode: YOLO (no guardrails — all commands execute automatically)";
        app.push_transcript(TranscriptItem::System(msg.to_string()));
        app.scroll_to_bottom();
        app.show_toast(msg, ToastLevel::Warning);
    } else {
        app.mode = crate::agent::ExecutionMode::Auto;
        app.shared_mode.set(app.mode);
        let msg = "Mode: AUTO (guardrails active — high-risk commands prompt)";
        app.push_transcript(TranscriptItem::System(msg.to_string()));
        app.scroll_to_bottom();
        app.show_toast(msg, ToastLevel::Info);
    }
}
pub(super) async fn jobs_cmd(app: &mut App, rest: &str) {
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
pub(super) fn quit_cmd(app: &mut App) {
    app.should_quit = true;
}

pub(super) fn notify_cmd(app: &mut App, rest: &str) {
    let arg = rest.trim().to_ascii_lowercase();
    let mode = match arg.as_str() {
        "" | "bell" => crate::prefs::NotifyMode::Bell,
        "system" => crate::prefs::NotifyMode::System,
        "off" => crate::prefs::NotifyMode::Off,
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
        crate::prefs::NotifyMode::Bell => {
            "Turn notifications: terminal bell after turns longer than 30 s".to_string()
        }
        crate::prefs::NotifyMode::System => {
            "Turn notifications: system notification after turns longer than 30 s".to_string()
        }
        crate::prefs::NotifyMode::Off => "Turn notifications: off".to_string(),
    };
    app.push_transcript(TranscriptItem::System(msg.clone()));
    app.scroll_to_bottom();
    app.show_toast(msg, ToastLevel::Info);
}

/// Parse `/code` arguments into an action and operands.
pub(crate) fn parse_code_args(rest: &str) -> CodeAction {
    let mut parts = rest.split_whitespace();
    match parts.next() {
        None => CodeAction::Status,
        Some("status") => CodeAction::Status,
        Some("map") => CodeAction::Map(parts.next().map(str::to_string)),
        Some("outline") => CodeAction::Outline(parts.next().unwrap_or("").to_string()),
        Some("show") => CodeAction::Show(parts.next().unwrap_or("").to_string()),
        Some("search") => CodeAction::Search(parts.next().unwrap_or("").to_string()),
        Some("def") => CodeAction::Def(parts.next().unwrap_or("").to_string()),
        Some("refs") => CodeAction::Refs(parts.next().unwrap_or("").to_string()),
        Some("impls") => CodeAction::Impls(parts.next().unwrap_or("").to_string()),
        Some("check") => CodeAction::Check(parts.map(str::to_string).collect()),
        Some("index") => CodeAction::Index(incremental_flag(&mut parts)),
        Some("auto") => match parts.next() {
            Some("on") | Some("true") | Some("1") => CodeAction::Auto(true),
            Some("off") | Some("false") | Some("0") => CodeAction::Auto(false),
            Some(other) => CodeAction::Unknown(format!("auto {other}")),
            None => CodeAction::Unknown("auto".to_string()),
        },
        Some(other) => CodeAction::Unknown(other.to_string()),
    }
}

/// Action selected by `/code <action> [args...]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CodeAction {
    Status,
    Map(Option<String>),
    Outline(String),
    Show(String),
    Search(String),
    Def(String),
    Refs(String),
    Impls(String),
    Check(Vec<String>),
    Index(bool),
    Auto(bool),
    Unknown(String),
}

/// Consume any `--incremental` tokens from the remaining args.
fn incremental_flag(parts: &mut std::str::SplitWhitespace<'_>) -> bool {
    parts.any(|arg| arg == "--incremental")
}

fn code_usage() -> String {
    "Usage: /code status | map [path] | outline <file> | show <file:symbol|file:line> | \
search <query> | def <target> | refs <symbol> | impls <target> | check [files] | \
index | auto [on|off]"
        .to_string()
}

/// Build the `file:selector` target for `/code show`.
fn show_selector(target: &str) -> Result<(String, crate::code::model::ShowSelector), String> {
    match crate::config::parse_show_target(target) {
        Some((path, crate::config::CodeShowTarget::Line(line))) => {
            Ok((path, crate::code::model::ShowSelector::Line(line)))
        }
        Some((path, crate::config::CodeShowTarget::Symbol(symbol))) => {
            Ok((path, crate::code::model::ShowSelector::Symbol(symbol)))
        }
        None => Err(format!(
            "invalid show target '{target}': expected file:symbol or file:line"
        )),
    }
}

/// Build the `def` target for `/code def`.
fn def_target(target: &str) -> crate::code::model::DefTarget {
    match crate::config::parse_locate_target(target) {
        Some(crate::config::CodeLocateTarget::Location { path, line, col }) => {
            crate::code::model::DefTarget::Location { path, line, col }
        }
        _ => crate::code::model::DefTarget::Symbol(target.to_string()),
    }
}

/// Run one code intelligence action synchronously against `workdir`.
pub(crate) fn run_code_action(
    workdir: &std::path::Path,
    action: CodeAction,
) -> Result<String, String> {
    use crate::code::format as code_format;
    use crate::code::CodeWorkspace;

    let ws = CodeWorkspace::new(workdir.to_path_buf());
    match action {
        CodeAction::Status => Ok(code_format::format_status(&ws.status())),
        CodeAction::Map(scope) => Ok(code_format::format_repo_map(
            &ws.map(scope.as_deref(), 80)
                .map_err(|err| format!("{err:#}"))?,
        )),
        CodeAction::Outline(file) => {
            if file.is_empty() {
                return Err(code_usage());
            }
            Ok(code_format::format_outline(
                &ws.outline(&file, 200).map_err(|err| format!("{err:#}"))?,
            ))
        }
        CodeAction::Show(target) => {
            if target.is_empty() {
                return Err(code_usage());
            }
            let (path, selector) = show_selector(&target)?;
            Ok(code_format::format_symbol_slice(
                &ws.show(&path, &selector, 120)
                    .map_err(|err| format!("{err:#}"))?,
            ))
        }
        CodeAction::Search(query) => {
            if query.is_empty() {
                return Err(code_usage());
            }
            Ok(code_format::format_search(
                &ws.search(&query, 30).map_err(|err| format!("{err:#}"))?,
            ))
        }
        CodeAction::Def(target) => {
            if target.is_empty() {
                return Err(code_usage());
            }
            let parsed = def_target(&target);
            Ok(code_format::format_def(
                &ws.def(&parsed).map_err(|err| format!("{err:#}"))?,
            ))
        }
        CodeAction::Refs(target) => {
            if target.is_empty() {
                return Err(code_usage());
            }
            Ok(code_format::format_refs(
                &ws.refs(&target, crate::code::model::RefRoleFilter::Read, 50)
                    .map_err(|err| format!("{err:#}"))?,
            ))
        }
        CodeAction::Impls(target) => {
            if target.is_empty() {
                return Err(code_usage());
            }
            Ok(code_format::format_impls(
                &ws.impls(&target, 50).map_err(|err| format!("{err:#}"))?,
            ))
        }
        CodeAction::Check(files) => Ok(code_format::format_syntax_check(
            &ws.check(&files).map_err(|err| format!("{err:#}"))?,
        )),
        CodeAction::Index(_) => Err(
            "`/code index` runs asynchronously; the result arrives when indexing finishes."
                .to_string(),
        ),
        CodeAction::Auto(_) => {
            Err("`/code auto on|off` is handled by the TUI; pass on or off.".to_string())
        }
        CodeAction::Unknown(other) => {
            Err(format!("Unknown /code action '{other}'. {}", code_usage()))
        }
    }
}

/// Spawn a non-blocking background SCIP index run guarded by `app.code_indexing`.
pub(crate) fn spawn_auto_index(app: &mut App, event_tx: &mpsc::UnboundedSender<AgentEvent>) {
    if app.code_indexing {
        return;
    }
    let workdir = app.workdir.clone();
    app.code_indexing = true;
    app.push_transcript(TranscriptItem::System(
        "Background SCIP auto-index: indexing workspace…".to_string(),
    ));
    app.scroll_to_bottom();
    let tx = event_tx.clone();
    tokio::spawn(async move {
        let result = run_indexers_summary(
            workdir,
            crate::code::scip::indexer::Strategy::ReindexOnSourceChange,
        )
        .await;
        let _ = tx.send(AgentEvent::CodeIndexFinished { result });
    });
}

/// Policy deciding when background auto-index should run: at startup when
/// opted in and the cache needs rebuilding, and periodically (when
/// `interval_secs > 0`) when sources changed since the last manifest write.
pub(crate) struct AutoIndexPolicy {
    enabled: bool,
    interval: std::time::Duration,
    last_checked: Option<std::time::Instant>,
    fingerprint: Option<String>,
}

impl AutoIndexPolicy {
    /// Build a policy from the flag, prefs, and workspace config.
    pub(crate) fn new(
        flag: bool,
        interval_secs: u64,
        prefs_store: &Option<crate::prefs::PrefsStore>,
        workdir: &std::path::Path,
    ) -> Self {
        let enabled = flag || Self::stored_auto_index(prefs_store, workdir) == Some(true);
        Self {
            enabled,
            interval: std::time::Duration::from_secs(interval_secs),
            last_checked: None,
            fingerprint: None,
        }
    }

    /// Whether a background index run should start now.
    pub(crate) fn needs_run(&mut self, app: &App) -> bool {
        if !self.enabled {
            return false;
        }
        if app.code_indexing {
            return false;
        }
        if crate::code::scip::indexer::cache_needs_rebuild(&app.workdir) {
            return true;
        }
        let fingerprint = match manifest_fingerprint(&app.workdir) {
            Some(fingerprint) => fingerprint,
            None => return false,
        };
        let changed = self.fingerprint.as_ref() != Some(&fingerprint);
        self.fingerprint = Some(fingerprint);
        changed
    }

    /// Whether the periodic interval elapsed since the last check.
    pub(crate) fn due(&mut self) -> bool {
        if self.interval.is_zero() {
            return false;
        }
        match self.last_checked {
            Some(at) if at.elapsed() < self.interval => false,
            _ => {
                self.last_checked = Some(std::time::Instant::now());
                true
            }
        }
    }

    fn stored_auto_index(
        prefs_store: &Option<crate::prefs::PrefsStore>,
        workdir: &std::path::Path,
    ) -> Option<bool> {
        let from_prefs = prefs_store
            .as_ref()
            .and_then(|store| store.load().ok())
            .and_then(|prefs| prefs.scip_auto_index);
        match from_prefs {
            Some(value) => Some(value),
            None => crate::code::scip::config::ScipConfig::load(workdir)
                .ok()
                .map(|config| config.auto_index),
        }
    }
}

/// Hash of manifest mtimes and per-indexer source counts; `None` without a manifest.
fn manifest_fingerprint(workdir: &std::path::Path) -> Option<String> {
    let cache_dir = crate::code::scip::config::default_cache_dir(workdir).ok()?;
    let path = crate::code::scip::manifest::manifest_path(&cache_dir);
    let meta = std::fs::metadata(&path).ok()?;
    let mtime = meta.modified().ok()?;
    let manifest = crate::code::scip::manifest::load_manifest(&cache_dir);
    let mut parts = vec![format!(
        "{}",
        mtime
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    )];
    let mut names: Vec<&String> = manifest.indexers.keys().collect();
    names.sort();
    for name in names {
        let entry = &manifest.indexers[name];
        parts.push(format!("{}:{}", name, entry.sources.len()));
    }
    Some(parts.join("|"))
}

/// Persist the auto-index preference and confirm via toast.
pub(crate) fn set_auto_index(app: &mut App, enabled: bool) {
    if let Some(store) = app.prefs_store.as_ref() {
        let mut prefs = match store.load() {
            Ok(prefs) => prefs,
            Err(err) => {
                app.push_transcript(TranscriptItem::Error(format!(
                    "Failed to read preferences: {err:#}"
                )));
                app.scroll_to_bottom();
                return;
            }
        };
        prefs.scip_auto_index = Some(enabled);
        if let Err(err) = store.save(&prefs) {
            app.push_transcript(TranscriptItem::Error(format!(
                "Failed to save preference: {err:#}"
            )));
            app.scroll_to_bottom();
            return;
        }
    }
    let msg = if enabled {
        "Background auto-index enabled: the TUI indexes the workspace in the background when the cache is missing or stale."
            .to_string()
    } else {
        "Background auto-index disabled.".to_string()
    };
    app.push_transcript(TranscriptItem::System(msg.clone()));
    app.scroll_to_bottom();
    app.show_toast(msg, ToastLevel::Info);
}

/// Run detected and custom indexers, returning a human summary of the report.
async fn run_indexers_summary(
    workdir: std::path::PathBuf,
    strategy: crate::code::scip::indexer::Strategy,
) -> Result<String, String> {
    use crate::code::scip::indexer::{self, IndexRunOptions, DEFAULT_INDEX_TIMEOUT_SECS};
    let report = indexer::run_indexers(
        &workdir,
        IndexRunOptions {
            indexer: None,
            timeout_secs: DEFAULT_INDEX_TIMEOUT_SECS,
            out: None,
            strategy,
        },
    )
    .await
    .map_err(|err| format!("{err:#}"))?;
    let summary = crate::code::format::format_index_run_report(&report);
    if report
        .outcomes
        .iter()
        .all(|o| o.status == indexer::IndexerStatus::SkippedFresh)
    {
        return Ok("SCIP index is fresh; no indexer needed a rerun.".to_string());
    }
    Ok(if report.any_success() {
        format!("SCIP index updated.\n{}", summary.trim_end())
    } else {
        format!("No SCIP index produced.\n{}", summary.trim_end())
    })
}

/// Spawn a background indexer run guarded by `app.code_indexing`.
pub(super) fn spawn_code_index(
    app: &mut App,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    strategy: crate::code::scip::indexer::Strategy,
) {
    if app.code_indexing {
        app.push_transcript(TranscriptItem::System(
            "SCIP index already running; wait for it to finish.".to_string(),
        ));
        app.scroll_to_bottom();
        return;
    }
    app.code_indexing = true;
    app.push_transcript(TranscriptItem::System(
        "Indexing workspace in the background…".to_string(),
    ));
    app.scroll_to_bottom();
    let workdir = app.workdir.clone();
    let tx = event_tx.clone();
    tokio::spawn(async move {
        let result = run_indexers_summary(workdir, strategy).await;
        let _ = tx.send(AgentEvent::CodeIndexFinished { result });
    });
}

/// `/code` — run a `harness code` intelligence action against the workspace.
pub(super) async fn code_cmd(
    app: &mut App,
    rest: &str,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
) {
    let action = parse_code_args(rest);
    let action = match action {
        CodeAction::Index(incremental) => {
            let strategy = if incremental {
                crate::code::scip::indexer::Strategy::ReindexOnSourceChange
            } else {
                crate::code::scip::indexer::Strategy::FullOnly
            };
            spawn_code_index(app, event_tx, strategy);
            return;
        }
        CodeAction::Auto(enabled) => {
            set_auto_index(app, enabled);
            return;
        }
        other => other,
    };
    let workdir = app.workdir.clone();
    let result = tokio::task::spawn_blocking(move || run_code_action(&workdir, action))
        .await
        .unwrap_or_else(|err| Err(format!("code task failed: {err}")));
    app.push_transcript(match result {
        Ok(text) => TranscriptItem::System(text),
        Err(err) => TranscriptItem::Error(format!("code error: {err}")),
    });
    app.scroll_to_bottom();
}
