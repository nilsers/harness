mod cli;
mod events;
mod goal;
mod jobs;
mod openrouter;
mod parser;
mod serve;
use anyhow::{Context, Result};
use clap::{CommandFactory, FromArgMatches};
use std::sync::Arc;

use harness_agent::agent::{Agent, ExecutionMode};
use harness_agent::components::{runner::run_component, ComponentRegistry};
use harness_agent::config::{DEFAULT_OPENAI_MODEL, DEFAULT_OPENROUTER_BASE_URL};
use harness_agent::herdr::HerdrResumeDefaults;
use harness_agent::llm::{ModelEntry, OpenAiClient};
use harness_agent::model_limits::DEFAULT_MAX_OUTPUT_BYTES_CAP;
use harness_agent::prefs::PrefsStore;
use harness_agent::providers;
use harness_agent::session::{format_relative_age, SessionStore};
use harness_agent::tool::jobs::run_job_command;
use harness_providers::Provider;
use parser::{Config, SubCommand};

#[allow(clippy::print_stdout, clippy::print_stderr)]
#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();

    let matches = Config::command().get_matches();
    let explicit_api_key = parser::explicit_api_key(&matches);
    let explicit_base_url = parser::explicit_base_url(&matches);
    let explicit_model = parser::explicit_model(&matches);
    let explicit_reasoning_effort = parser::explicit_reasoning_effort(&matches);
    let mut parsed = Config::from_arg_matches(&matches).unwrap_or_else(|err| err.exit());
    let command = parsed.command.clone();
    if let Some(SubCommand::Login(login_args)) = &command {
        let exit_code = cli::run_login_subcommand(login_args).await;
        if exit_code != 0 {
            std::process::exit(exit_code);
        }
        return Ok(());
    }
    if let Some(SubCommand::Providers(providers_args)) = &command {
        let exit_code = run_providers_subcommand(providers_args);
        if exit_code != 0 {
            std::process::exit(exit_code);
        }
        return Ok(());
    }

    let providers_cfg = match providers::ProviderStore::load_global() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("Error: {err:#}");
            std::process::exit(2);
        }
    };
    let has_any_base_url = parsed
        .base_url
        .as_deref()
        .is_some_and(|url| !url.trim().is_empty());
    let requested_provider_name = parsed
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .or_else(|| {
            if !parsed.mlx && !parsed.openrouter && !has_any_base_url {
                providers_cfg.default_provider_name().map(str::to_string)
            } else {
                None
            }
        });
    let resolved_provider = match requested_provider_name {
        Some(ref name) => match providers_cfg.resolve(name) {
            Ok(resolved) => Some(resolved),
            Err(err) => {
                eprintln!("Error: {err:#}");
                std::process::exit(2);
            }
        },
        None => None,
    };
    let mut provider_reasoning_effort = None;
    if let Some(ref resolved) = resolved_provider {
        let has_explicit_base_url = explicit_base_url
            .as_deref()
            .is_some_and(|url| !url.trim().is_empty());
        if !has_explicit_base_url {
            parsed.base_url = Some(resolved.profile.base_url.clone());
        }
        if resolved.profile.is_mlx() {
            parsed.mlx = true;
        }
        if resolved.profile.is_openrouter() {
            parsed.openrouter = true;
        }
        let has_explicit_model = explicit_model
            .as_deref()
            .is_some_and(|model| !model.trim().is_empty());
        if !has_explicit_model {
            if let Some(ref model) = resolved.profile.model {
                parsed.model = Some(model.clone());
            }
        }
        if explicit_reasoning_effort.is_none() {
            provider_reasoning_effort = resolved.profile.reasoning_effort;
        }
    }

    let openrouter_mode = parsed.openrouter
        || parsed
            .base_url
            .as_deref()
            .is_some_and(|url| url.trim().trim_end_matches('/') == DEFAULT_OPENROUTER_BASE_URL);
    if openrouter_mode {
        let provider_env_key = resolved_provider
            .as_ref()
            .and_then(|resolved| resolved.profile.api_key_env.as_deref())
            .and_then(|name| std::env::var(name.trim()).ok());
        let openrouter_env = provider_env_key.or_else(|| std::env::var("OPENROUTER_API_KEY").ok());
        let has_higher_priority_key = [explicit_api_key.as_deref(), openrouter_env.as_deref()]
            .into_iter()
            .flatten()
            .any(|value| !value.trim().is_empty());
        let stored = if has_higher_priority_key {
            None
        } else {
            match openrouter::OpenRouterCredentialStore::load_global() {
                Ok(stored) => stored,
                Err(err) => {
                    eprintln!("Failed to load OpenRouter credentials: {err:#}");
                    std::process::exit(1);
                }
            }
        };
        let profile_inline_key = resolved_provider
            .as_ref()
            .and_then(|resolved| resolved.profile.api_key.as_deref());
        let openai_env = std::env::var("OPENAI_API_KEY").ok();
        parsed.api_key = openrouter::resolve_openrouter_api_key(
            explicit_api_key.as_deref(),
            openrouter_env.as_deref(),
            stored.as_deref().or(profile_inline_key),
            openai_env.as_deref(),
        );
    } else if let Some(ref resolved) = resolved_provider {
        let openai_env = std::env::var("OPENAI_API_KEY").ok();
        parsed.api_key = providers::resolve_provider_api_key(
            &resolved.profile,
            explicit_api_key.as_deref(),
            openai_env.as_deref(),
            |name| std::env::var(name).ok(),
        );
    }
    let expectation_path = parsed.expectations.clone();
    let mut config = harness_agent::config::Config::from(parsed);
    if explicit_reasoning_effort.is_none() {
        if let Some(effort) = provider_reasoning_effort {
            config.reasoning_effort = Some(effort);
        }
    }
    if let Some(path) = expectation_path {
        let input = std::fs::read_to_string(&path)
            .with_context(|| format!("Failed to read expectations pack '{}'", path.display()))?;
        config.expectations = Some(
            harness_agent::rules::expectations::ExpectationPack::parse(&input).map_err(
                |reason| {
                    anyhow::anyhow!("Invalid expectations pack '{}': {reason}", path.display())
                },
            )?,
        );
    }

    if let Some(log_path) = config.resolved_debug_log_path() {
        let actual_path = harness_agent::debug_log::init(log_path)?;
        harness_agent::debug_log::log(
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

    if let Some(SubCommand::Serve(ref serve_args)) = command {
        serve::run_serve_subcommand(serve_args, config).await?;
        return Ok(());
    }

    if let Some(SubCommand::Jobs(ref jobs_args)) = command {
        let cmd = match jobs::try_build_jobs_command(jobs_args) {
            Ok(cmd) => cmd,
            Err(msg) => {
                eprintln!("Error: {msg}");
                std::process::exit(2);
            }
        };
        let output = run_job_command(cmd).await;
        println!("{output}");
        return Ok(());
    }

    if let Some(SubCommand::Upgrade(ref upgrade_args)) = command {
        match harness_tui::upgrade::run_upgrade(
            upgrade_args.check,
            upgrade_args.version.as_deref(),
            upgrade_args.force,
        )
        .await?
        {
            harness_tui::upgrade::UpgradeOutcome::AlreadyUpToDate { current, latest } => {
                println!("harness v{current} is already up to date (latest: v{latest}).");
            }
            harness_tui::upgrade::UpgradeOutcome::UpdateAvailable { current, latest } => {
                println!(
                    "Update available: v{latest} (current: v{current}). Run `harness upgrade` to install."
                );
            }
            harness_tui::upgrade::UpgradeOutcome::Upgraded { from, to, exe_path } => {
                println!(
                    "Upgraded harness from v{from} to v{to} ({}).",
                    exe_path.display()
                );
            }
        }
        return Ok(());
    }

    if let Some(SubCommand::Mcp(ref mcp_args)) = command {
        let workdir = config.resolved_workdir();
        let cred_store = match harness_agent::mcp::oauth::CredentialStore::global() {
            Ok(c) => c,
            Err(err) => {
                eprintln!("Failed to open credential store: {err:#}");
                std::process::exit(1);
            }
        };
        let exit_code = cli::run_mcp_subcommand(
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

    if let Some(SubCommand::Run(ref run_args)) = command {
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

    if let Some(SubCommand::Sessions(ref sessions_args)) = command {
        let store = SessionStore::global()?;
        match sessions_args.command {
            None | Some(parser::SessionsCommands::List) => {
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
            }
            Some(parser::SessionsCommands::Rename { ref id, ref title }) => {
                match store.rename(id, title) {
                    Ok(()) => println!("Session '{id}' renamed to '{title}'."),
                    Err(err) => {
                        eprintln!("Failed to rename session: {err}");
                        std::process::exit(1);
                    }
                }
            }
            Some(parser::SessionsCommands::Delete { ref id }) => match store.load(id) {
                Ok(session) => match store.delete(&session.id) {
                    Ok(()) => println!("Deleted session '{}'.", session.id),
                    Err(err) => {
                        eprintln!("Failed to delete session: {err}");
                        std::process::exit(1);
                    }
                },
                Err(err) => {
                    eprintln!("Failed to find session '{id}': {err}");
                    std::process::exit(1);
                }
            },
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
            std::process::exit(2);
        }
        let (id_or_prefix, new_title) = (parts[0], parts[1]);
        match store.rename(id_or_prefix, new_title) {
            Ok(()) => {
                println!("Session '{}' renamed to '{}'.", id_or_prefix, new_title);
            }
            Err(err) => {
                eprintln!("Failed to rename session: {}", err);
                std::process::exit(1);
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
    if (openrouter_mode || (!config.mlx && !harness_agent::config::is_local_base_url(&base_url)))
        && config
            .api_key
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
    {
        let err_msg = format!("Missing API key for {base_url}");
        eprintln!("Error: {err_msg}.");
        if openrouter_mode {
            eprintln!("Hint: run `harness login openrouter` or export OPENROUTER_API_KEY=....");
        } else if let Some(hint) = harness_tui::ui::suggest_error_remediation(&err_msg) {
            eprintln!("Hint: {hint}, or use `--mlx` / a local `--base-url`.");
        } else {
            eprintln!("Hint: export OPENAI_API_KEY=... or pass --mlx / a local --base-url.");
        }
        std::process::exit(2);
    }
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
            None if config.mlx
                || openrouter_mode
                || harness_agent::config::is_local_base_url(&base_url) =>
            {
                let (first, entries) =
                    OpenAiClient::fetch_first_model_entry(&base_url, config.api_key.as_deref())
                        .await?;
                discovered_entries = entries;
                first
            }
            None => saved_prefs
                .model
                .clone()
                .unwrap_or_else(|| DEFAULT_OPENAI_MODEL.to_string()),
        },
    };
    let reasoning_effort = config.reasoning_effort.or(saved_prefs.reasoning_effort);
    let icon_mode = config.icons.or(saved_prefs.icon_mode).unwrap_or_default();

    let mode = if config.yolo_mode() {
        ExecutionMode::Yolo
    } else if config.auto_approve() {
        ExecutionMode::Auto
    } else {
        ExecutionMode::Confirm
    };
    let workdir_display = workdir.display().to_string();

    let client = Arc::new(OpenAiClient::new(
        base_url.clone(),
        config.api_key.clone(),
        model.clone(),
        reasoning_effort,
    ));
    if !saved_prefs.reasoning_efforts_by_model.is_empty() {
        client.seed_reasoning_effort_prefs(saved_prefs.reasoning_efforts_by_model.clone());
    }
    if let Some(effort) = config.reasoning_effort {
        if !client
            .supported_reasoning_efforts(&model)
            .contains(&Some(effort))
        {
            eprintln!(
                "Warning: reasoning effort '{effort}' is not supported by model '{model}';                  omitting it and using the server default."
            );
        } else {
            client.set_reasoning_effort(Some(effort));
        }
    }
    if !discovered_entries.is_empty() {
        client.seed_reported_context_windows(&discovered_entries);
        client.seed_reported_reasoning_efforts(&discovered_entries);
    }
    let mut startup_warnings: Vec<String> = Vec::new();
    let cred_store = harness_agent::mcp::oauth::CredentialStore::global().ok();
    let mcp_manager = match cred_store {
        Some(cred_store) => {
            harness_agent::mcp::McpManager::from_config_with_store(
                &workdir,
                config.mcp_config.as_deref(),
                config.mcp_servers.as_deref(),
                cred_store,
            )
            .await
        }
        None => Err(anyhow::anyhow!("HOME is not set; MCP disabled")),
    };
    let mcp_manager = match mcp_manager {
        Ok(mgr) => Arc::new(mgr),
        Err(err) => {
            let msg = format!("Failed to load MCP config: {err:#}");
            harness_agent::debug_log::log("mcp.config", &msg);
            startup_warnings.push(msg);
            Arc::new(harness_agent::mcp::McpManager::empty())
        }
    };
    let tasks_enabled = !config.no_tasks && saved_prefs.tasks_enabled.unwrap_or(true);
    let decisions_enabled = !config.no_decisions;
    let mut agent = Agent::new(client, &config, mode)
        .with_mcp_manager(Arc::clone(&mcp_manager))
        .await;
    agent.set_tasks_enabled(tasks_enabled);
    agent.set_decisions_enabled(decisions_enabled);
    if !saved_prefs.context_windows_by_model.is_empty() {
        agent.seed_context_window_prefs(saved_prefs.context_windows_by_model.clone());
    }
    let resolved_budgets = agent.budgets();
    if harness_agent::debug_log::is_enabled() {
        harness_agent::debug_log::log(
            "startup",
            &format!(
                "resolved model={model} context_window={} ({}) compact_tokens={} max_output_bytes={} reasoning_effort={:?} mode={:?} resumed_session={}",
                resolved_budgets.context_window,
                resolved_budgets.source,
                resolved_budgets.compact_tokens,
                resolved_budgets.max_output_bytes,
                agent.reasoning_effort(),
                agent.execution_mode(),
                initial_session.as_ref().map(|s| s.id.as_str()).unwrap_or("none")
            ),
        );
        harness_agent::debug_log::log_block(
            "startup.system_prompt",
            "resolved system prompt",
            agent.system_prompt_text(),
        );
    }
    if let Some(ref session) = initial_session {
        agent.load_session(session);
        agent.set_cumulative_tokens(session.usage.total_tokens);
    }

    let mut initial_images = Vec::new();
    if !config.images.is_empty() {
        let store = match harness_agent::image::AttachmentStore::global() {
            Ok(store) => store,
            Err(err) => {
                mcp_manager.shutdown().await;
                return Err(err);
            }
        };
        for path in &config.images {
            match store.ingest_file(path, &workdir) {
                Ok(att) => initial_images.push(att),
                Err(err) => {
                    if config.goal.is_some() {
                        eprintln!("Failed to load --image '{}': {err:#}", path.display());
                        mcp_manager.shutdown().await;
                        std::process::exit(2);
                    }
                    startup_warnings.push(format!(
                        "Failed to load --image '{}': {err:#}",
                        path.display()
                    ));
                }
            }
        }
    }

    if let Some(objective) = config.goal.clone() {
        for w in &startup_warnings {
            eprintln!("[warning] {w}");
        }
        if let Some(path) = harness_agent::debug_log::log_path() {
            println!("[debug] Logging to {}", path.display());
        }
        let goal_compact_tokens = agent.budgets().compact_tokens;
        let exit_code = goal::run_headless_goal(
            agent,
            goal::HeadlessGoalConfig {
                objective: &objective,
                model: model.clone(),
                initial_images,
                verify_code: config.verify.as_deref(),
                max_iterations: config.max_goal_iterations_limit(),
                compact_tokens: goal_compact_tokens,
                compact_message_count: config.compact_message_count,
                initial_session: initial_session.clone(),
                session_store: session_store.clone(),
                json_output: config.json,
                event_handler: Some(events::emit_json_event),
            },
        )
        .await;
        mcp_manager.shutdown().await;
        if exit_code != 0 {
            std::process::exit(exit_code);
        }
        return Ok(());
    }

    harness_tui::theme::init_theme_detection();

    let theme_explicit = std::env::args().any(|a| a == "--theme" || a.starts_with("--theme="))
        || std::env::var_os("HARNESS_THEME").is_some_and(|v| !v.is_empty());
    let effective_theme = if theme_explicit {
        config.theme
    } else if let Some(saved) = saved_prefs.theme {
        saved
    } else {
        let detected = harness_tui::theme::detect_terminal_theme();
        harness_agent::debug_log::log(
            "theme",
            &format!("auto-detected terminal theme: {detected}"),
        );
        detected
    };
    let initial_mode = agent.execution_mode();
    let initial_budgets = agent.budgets();
    let herdr_resume_defaults = HerdrResumeDefaults::from_config(&config);
    let tui_res = harness_tui::tui::run(
        agent,
        harness_tui::tui::TuiOptions {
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
            theme: effective_theme,
            icon_mode,
            check_for_updates: !config.no_update_check,
            herdr_resume_defaults,
            startup_warnings,
            tasks_enabled,
            mouse_capture: !config.no_mouse,
            initial_images,
        },
    )
    .await;
    mcp_manager.shutdown().await;
    tui_res?;
    Ok(())
}

#[allow(clippy::print_stdout, clippy::print_stderr)]
fn run_providers_subcommand(args: &parser::ProvidersArgs) -> i32 {
    let store = match providers::ProviderStore::global() {
        Ok(store) => store,
        Err(err) => {
            eprintln!("Error: {err:#}");
            return 1;
        }
    };
    match &args.command {
        Some(parser::ProvidersCommands::Path) => {
            println!("{}", store.path().display());
            0
        }
        Some(parser::ProvidersCommands::Init { force }) => {
            if store.path().exists() && !force {
                eprintln!(
                    "Error: {} already exists (pass --force to overwrite).",
                    store.path().display()
                );
                return 2;
            }
            let template = providers::ProvidersConfig::starter_template();
            if let Err(err) = store.save(&template) {
                eprintln!("Error: {err:#}");
                return 1;
            }
            println!(
                "Created starter provider profiles at {}",
                store.path().display()
            );
            0
        }
        None | Some(parser::ProvidersCommands::List) => {
            let cfg = match store.load() {
                Ok(cfg) => cfg,
                Err(err) => {
                    eprintln!("Error: {err:#}");
                    return 2;
                }
            };
            let default_name = cfg.default_provider_name();
            for (name, (profile, source)) in cfg.merged() {
                let default_tag = if default_name == Some(name.as_str()) {
                    " [default]"
                } else {
                    ""
                };
                let model_part = profile
                    .model
                    .as_deref()
                    .map(|m| format!("  model={m}"))
                    .unwrap_or_default();
                println!(
                    "{:<14} {}  [{}]{default_tag}{model_part}",
                    name,
                    profile.base_url,
                    source.label()
                );
            }
            0
        }
    }
}
