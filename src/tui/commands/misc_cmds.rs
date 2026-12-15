//! Misc slash commands: help, debug, icons, auto-approve, jobs, quit.

use crate::debug_log;
use crate::markdown::IconMode;
use crate::session::TranscriptItem;

use super::super::state::{App, ToastLevel};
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
        "Shortcuts: Ctrl+J/Shift+Enter newline | Ctrl+S sessions | Ctrl+E expand/collapse | Ctrl+Y copy | Shift+Tab plan | Ctrl+A auto | Tab complete"
            .to_string(),
    );
    app.push_transcript(TranscriptItem::System(lines.join("\n")));
    app.scroll_to_bottom();
}
pub(super) async fn mcp_cmd(app: &mut App) {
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
    for report in reports {
        let mut flags = Vec::new();
        if report.requires_approval {
            flags.push("requires-approval");
        }
        if report.read_only {
            flags.push("read-only");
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
    app.push_transcript(TranscriptItem::System(lines.join("\n")));
    app.scroll_to_bottom();
}

pub(super) fn debug_cmd(app: &mut App, rest: &str) {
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
pub(super) fn auto_cmd(app: &mut App) {
    app.toggle_auto_approve();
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
