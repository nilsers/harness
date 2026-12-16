mod agent;
mod browser;
mod components;
mod config;
mod crypto;
mod debug_log;
mod goal;
mod guardrails;
mod headless;
mod herdr;
mod hooks;
mod llm;
mod markdown;
mod mcp;
mod model_limits;
mod osc;
mod plan;
mod prefs;
mod pricing;
mod session;
mod skills;
mod snapshots;
mod theme;
mod tool;
mod tui;
mod ui;
mod upgrade;

use anyhow::Result;
use clap::Parser;
use std::sync::Arc;

use crate::herdr::HerdrResumeDefaults;

use crate::agent::{Agent, ExecutionMode, SharedExecutionMode};
use crate::components::{runner::run_component, ComponentRegistry};
use crate::config::{Config, SubCommand, DEFAULT_OPENAI_MODEL};
use crate::llm::{ModelEntry, OpenAiClient};
use crate::model_limits::DEFAULT_MAX_OUTPUT_BYTES_CAP;
use crate::prefs::PrefsStore;
use crate::session::{format_relative_age, SessionStore};
use crate::tool::jobs::run_job_command;

#[allow(clippy::print_stdout, clippy::print_stderr)]
#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();

    let config = Config::parse();

    if let Some(log_path) = config.resolved_debug_log_path() {
        let actual_path = debug_log::init(log_path)?;
        debug_log::log(
            "startup",
            &format!(
                "harness v{} pid={} workdir={} base_url={} mlx={} stream={} confirm={} timeout={}s max_turns={} max_output_bytes={:?} context_window={:?} compact_tokens={:?} debug_log={}",
                env!("CARGO_PKG_VERSION"),
                std::process::id(),
                config.resolved_workdir().display(),
                config.resolved_base_url(),
                config.mlx,
                config.streaming_enabled(),
                config.confirm,
                config.timeout,
                config
                    .max_turns
                    .map(|t| t.to_string())
                    .unwrap_or_else(|| "default".to_string()),
                config.max_output_bytes,
                config.context_window,
                config.compact_tokens,
                actual_path.display()
            ),
        );
    }

    if let Some(SubCommand::Jobs(ref jobs_args)) = config.command {
        let cmd = headless::build_jobs_command(jobs_args);
        let output = run_job_command(cmd).await;
        println!("{output}");
        return Ok(());
    }

    if let Some(SubCommand::Upgrade(ref upgrade_args)) = config.command {
        match upgrade::run_upgrade(
            upgrade_args.check,
            upgrade_args.version.as_deref(),
            upgrade_args.force,
        )
        .await?
        {
            upgrade::UpgradeOutcome::AlreadyUpToDate { current, latest } => {
                println!("harness v{current} is already up to date (latest: v{latest}).");
            }
            upgrade::UpgradeOutcome::UpdateAvailable { current, latest } => {
                println!(
                    "Update available: v{latest} (current: v{current}). Run `harness upgrade` to install."
                );
            }
            upgrade::UpgradeOutcome::Upgraded { from, to, exe_path } => {
                println!(
                    "Upgraded harness from v{from} to v{to} ({}).",
                    exe_path.display()
                );
            }
        }
        return Ok(());
    }

    if let Some(SubCommand::Mcp(ref mcp_args)) = config.command {
        let workdir = config.resolved_workdir();
        let cred_store = crate::mcp::oauth::CredentialStore::global();
        let exit_code = headless::run_mcp_subcommand(
            mcp_args,
            &workdir,
            config.mcp_config.as_deref(),
            config.mcp_servers.as_deref(),
            cred_store,
        )
        .await;
        if exit_code != 0 {
            std::process::exit(exit_code);
        }
        return Ok(());
    }

    if let Some(SubCommand::Run(ref run_args)) = config.command {
        let workdir = config.resolved_workdir();
        let registry = ComponentRegistry::load(&workdir);

        if run_args.list || run_args.name.is_none() {
            let list = registry.list();
            if list.is_empty() {
                println!(
                    "No components configured. Create .harness/components.json or executable scripts in .harness/bin/."
                );
            } else {
                for spec in list {
                    let ro = if registry.is_read_only_component(&spec.name) {
                        " [read-only]"
                    } else {
                        ""
                    };
                    let desc = if spec.description.is_empty() {
                        spec.command.as_deref().unwrap_or("composite component")
                    } else {
                        spec.description.as_str()
                    };
                    println!("{:<16} {desc}{ro}", spec.name);
                }
            }
            return Ok(());
        }

        let name = run_args.name.as_deref().unwrap_or_default();
        let res = run_component(
            &registry,
            name,
            &run_args.extra_args,
            run_args.raw,
            &workdir,
            config.timeout,
            config
                .max_output_bytes
                .unwrap_or(DEFAULT_MAX_OUTPUT_BYTES_CAP),
        )
        .await?;
        print!("{}", res.output);
        if res.exit_code != 0 {
            std::process::exit(res.exit_code);
        }
        return Ok(());
    }

    let session_store = SessionStore::global().ok();

    if config.sessions {
        let store = SessionStore::global()?;
        let list = store.list()?;
        if list.is_empty() {
            println!("No saved sessions in ~/.harness/sessions.");
        } else {
            for s in list {
                let age = format_relative_age(s.updated_at);
                println!(
                    "{}  ({age}, {} msgs, {})  {}",
                    s.id, s.message_count, s.model, s.title
                );
            }
        }
        return Ok(());
    }

    if let Some(ref rename_spec) = config.rename {
        let store = SessionStore::global()?;
        let parts: Vec<&str> = rename_spec.splitn(2, ' ').collect();
        if parts.len() != 2 {
            eprintln!("Usage: harness --rename '<session_id_or_prefix> <new title>'");
            return Ok(());
        }
        let (id_or_prefix, new_title) = (parts[0], parts[1]);
        match store.rename(id_or_prefix, new_title) {
            Ok(()) => {
                println!("Session '{}' renamed to '{}'.", id_or_prefix, new_title);
            }
            Err(err) => {
                eprintln!("Failed to rename session: {}", err);
                return Ok(());
            }
        }
        return Ok(());
    }

    let workdir = config.resolved_workdir();
    let initial_session = if let Some(ref id) = config.resume {
        let store = SessionStore::global()?;
        Some(store.load(id)?)
    } else if config.continue_session {
        let store = SessionStore::global()?;
        Some(store.load_latest_for_workdir(&workdir)?)
    } else {
        None
    };

    let base_url = config.resolved_base_url();
    let prefs_store = PrefsStore::global().ok();
    let saved_prefs = prefs_store
        .as_ref()
        .and_then(|s| s.load().ok())
        .unwrap_or_default();

    let mut discovered_entries: Vec<ModelEntry> = Vec::new();
    let model = match config.explicit_model() {
        Some(m) => m,
        None => match saved_prefs.model_for(&base_url) {
            Some(saved) => saved.to_string(),
            None if config.mlx => {
                let (first, entries) =
                    OpenAiClient::fetch_first_model_entry(&base_url, config.api_key.as_deref())
                        .await?;
                discovered_entries = entries;
                first
            }
            None => DEFAULT_OPENAI_MODEL.to_string(),
        },
    };
    let reasoning_effort = config.reasoning_effort.or(saved_prefs.reasoning_effort);
    let icon_mode = config.icons.or(saved_prefs.icon_mode).unwrap_or_default();

    let mode = SharedExecutionMode::new(if config.yolo_mode() {
        ExecutionMode::Yolo
    } else if config.auto_approve() {
        ExecutionMode::Auto
    } else {
        ExecutionMode::Confirm
    });
    let workdir_display = workdir.display().to_string();

    let client = Arc::new(OpenAiClient::new(
        base_url.clone(),
        config.api_key.clone(),
        model.clone(),
        reasoning_effort,
    ));
    if !discovered_entries.is_empty() {
        client.seed_reported_context_windows(&discovered_entries);
    }
    let cred_store = crate::mcp::oauth::CredentialStore::global();
    let mcp_manager = match crate::mcp::McpManager::from_config_with_store(
        &workdir,
        config.mcp_config.as_deref(),
        config.mcp_servers.as_deref(),
        cred_store,
    )
    .await
    {
        Ok(mgr) => Arc::new(mgr),
        Err(err) => {
            debug_log::log(
                "mcp.config",
                &format!("failed to load MCP configs: {err:#}"),
            );
            Arc::new(crate::mcp::McpManager::empty())
        }
    };
    let mut agent = Agent::new(client, &config, mode).with_mcp_manager(Arc::clone(&mcp_manager));
    if !saved_prefs.context_windows_by_model.is_empty() {
        agent.seed_context_window_prefs(saved_prefs.context_windows_by_model.clone());
    }
    let resolved_budgets = agent.budgets();
    if debug_log::is_enabled() {
        debug_log::log(
            "startup",
            &format!(
                "resolved model={model} context_window={} ({}) compact_tokens={} max_output_bytes={} reasoning_effort={reasoning_effort:?} mode={:?} resumed_session={}",
                resolved_budgets.context_window,
                resolved_budgets.source,
                resolved_budgets.compact_tokens,
                resolved_budgets.max_output_bytes,
                agent.execution_mode(),
                initial_session.as_ref().map(|s| s.id.as_str()).unwrap_or("none")
            ),
        );
        debug_log::log_block(
            "startup.system_prompt",
            "resolved system prompt",
            agent.system_prompt_text(),
        );
    }
    if let Some(ref session) = initial_session {
        agent.load_messages(session.messages.clone());
        agent.set_cumulative_tokens(session.usage.total_tokens);
    }

    if let Some(objective) = config.goal.clone() {
        if let Some(path) = debug_log::log_path() {
            println!("[debug] Logging to {}", path.display());
        }
        let goal_compact_tokens = agent.budgets().compact_tokens;
        let exit_code = headless::run_headless_goal(
            agent,
            headless::HeadlessGoalConfig {
                objective: &objective,
                verify_code: config.verify.as_deref(),
                max_iterations: config.max_goal_iterations_limit(),
                compact_tokens: goal_compact_tokens,
                compact_message_count: config.compact_message_count,
                initial_session: initial_session.clone(),
                session_store: session_store.clone(),
            },
        )
        .await;
        mcp_manager.shutdown().await;
        if exit_code != 0 {
            std::process::exit(exit_code);
        }
        return Ok(());
    }

    let initial_mode = agent.execution_mode();
    let initial_budgets = agent.budgets();
    let herdr_resume_defaults = HerdrResumeDefaults::from_config(&config);
    tui::run(
        agent,
        tui::TuiOptions {
            mcp: Arc::clone(&mcp_manager),
            model,
            workdir,
            workdir_display,
            is_mlx: config.mlx,
            mode: initial_mode,
            max_goal_iterations: config.max_goal_iterations_limit(),
            budgets: initial_budgets,
            compact_message_count: config.compact_message_count,
            session_store,
            prefs_store,
            base_url,
            initial_session,
            theme: config.theme,
            icon_mode,
            check_for_updates: !config.no_update_check,
            herdr_resume_defaults,
        },
    )
    .await?;
    mcp_manager.shutdown().await;
    Ok(())
}
