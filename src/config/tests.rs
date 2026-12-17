#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::config::cli::*;
use clap::Parser;
use std::path::PathBuf;

fn unique_tmp(name: &str) -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("harness_test_{name}_{}_{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn yolo_flag_enables_auto_approve_and_yolo_mode() {
    let cfg = Config::parse_from(["harness", "--yolo"]);
    assert!(cfg.yolo_mode());
    assert!(cfg.auto_approve());
}

#[test]
fn yolo_overrides_confirm() {
    let cfg = Config::parse_from(["harness", "--yolo", "--confirm"]);
    assert!(cfg.yolo_mode());
    assert!(cfg.auto_approve());
}

#[test]
fn mlx_flag_sets_local_defaults_and_allows_auto_detect() {
    let cfg = Config::parse_from(["harness", "--mlx"]);
    assert!(cfg.mlx);
    assert_eq!(cfg.resolved_base_url(), DEFAULT_MLX_BASE_URL);
    assert_eq!(cfg.explicit_model(), None);
    assert!(cfg.streaming_enabled());
    assert!(cfg.auto_approve());
}

#[test]
fn explicit_overrides_win_over_mlx_defaults() {
    let cfg = Config::parse_from([
        "harness",
        "--mlx",
        "--base-url",
        "http://127.0.0.1:9090/v1",
        "--model",
        "mlx-community/Qwen2.5-Coder-7B-Instruct-4bit",
        "--no-stream",
        "--confirm",
    ]);
    assert_eq!(cfg.resolved_base_url(), "http://127.0.0.1:9090/v1");
    assert_eq!(
        cfg.explicit_model().as_deref(),
        Some("mlx-community/Qwen2.5-Coder-7B-Instruct-4bit")
    );
    assert!(!cfg.streaming_enabled());
    assert!(!cfg.auto_approve());
}

#[test]
fn agents_md_is_appended_to_system_prompt() {
    let tmpdir = unique_tmp("agents_md");
    std::fs::create_dir_all(&tmpdir).unwrap();
    std::fs::write(
        tmpdir.join("AGENTS.md"),
        "# Rules
- Be concise.",
    )
    .unwrap();
    let cfg = Config::parse_from(["harness", "--workdir", tmpdir.to_str().unwrap()]);
    let prompt = cfg.resolved_system_prompt();
    assert!(prompt.contains("# Rules"));
    assert!(prompt.contains("Be concise"));
    std::fs::remove_dir_all(&tmpdir).unwrap();
}

#[test]
fn no_agents_md_flag_disables_reading() {
    let tmpdir = unique_tmp("no_agents_md");
    std::fs::create_dir_all(&tmpdir).unwrap();
    std::fs::write(
        tmpdir.join("AGENTS.md"),
        "# Rules
- Be concise.",
    )
    .unwrap();
    let cfg = Config {
        command: None,
        mlx: false,
        mcp_config: None,
        mcp_servers: None,
        api_key: None,
        base_url: Some("http://localhost:8080/v1".to_string()),
        model: Some("test-model".to_string()),
        reasoning_effort: None,
        workdir: Some(tmpdir.clone()),
        timeout: 30,
        max_turns: None,
        max_output_bytes: None,
        confirm: false,
        yolo: false,
        no_stream: false,
        system_prompt: None,
        agents_md: false,
        global_agents_md: None,
        goal: None,
        verify: None,
        json: false,
        max_goal_iterations: 30,
        context_window: None,
        compact_tokens: None,
        compact_message_count: 24,
        compact_tokens_models: Vec::new(),
        progress_updates: true,
        max_tokens: None,
        continue_session: false,
        resume: None,
        sessions: false,
        theme: crate::theme::Theme::Ansi,
        icons: None,
        rename: None,
        debug: false,
        debug_log: None,
        no_update_check: false,
    };
    let prompt = cfg.resolved_system_prompt();
    assert!(!prompt.contains("# Rules"));
    assert!(!prompt.contains("Be concise"));
    std::fs::remove_dir_all(&tmpdir).unwrap();
}

#[test]
fn global_harness_agents_md_is_appended() {
    let fake_home = unique_tmp("global_agents_md_home");
    let tmpdir = unique_tmp("global_agents_md_workdir");
    std::fs::create_dir_all(fake_home.join(".harness")).unwrap();
    std::fs::create_dir_all(&tmpdir).unwrap();
    std::fs::write(
        fake_home.join(".harness").join("AGENTS.md"),
        "Global rule G-42.",
    )
    .unwrap();
    let mut cfg = Config::parse_from(["harness", "--workdir", tmpdir.to_str().unwrap()]);
    cfg.global_agents_md = Some(fake_home.join(".harness").join("AGENTS.md"));
    let prompt = cfg.resolved_system_prompt();
    assert!(prompt.contains("Global AGENTS.md (~/.harness/AGENTS.md)"));
    assert!(prompt.contains("Global rule G-42."));
    std::fs::remove_dir_all(&fake_home).unwrap();
    std::fs::remove_dir_all(&tmpdir).unwrap();
}

#[test]
fn missing_agents_md_does_not_error() {
    let tmpdir = unique_tmp("missing_agents_md");
    std::fs::create_dir_all(&tmpdir).unwrap();
    let cfg = Config::parse_from(["harness", "--workdir", tmpdir.to_str().unwrap()]);
    let _prompt = cfg.resolved_system_prompt(); // should not panic
    std::fs::remove_dir_all(&tmpdir).unwrap();
}

#[test]
fn parses_reasoning_effort_flag() {
    let default_cfg = Config::parse_from(["harness"]);
    assert_eq!(default_cfg.reasoning_effort, None);

    let high_cfg = Config::parse_from(["harness", "--reasoning-effort", "high"]);
    assert_eq!(high_cfg.reasoning_effort, Some(ReasoningEffort::High));

    let none_cfg = Config::parse_from(["harness", "--reasoning-effort", "none"]);
    assert_eq!(none_cfg.reasoning_effort, Some(ReasoningEffort::None));
}

#[test]
fn parses_theme_flag() {
    let default_cfg = Config::parse_from(["harness"]);
    assert_eq!(default_cfg.theme, crate::theme::Theme::Ansi);

    let dark_cfg = Config::parse_from(["harness", "--theme", "dark"]);
    assert_eq!(dark_cfg.theme, crate::theme::Theme::Dark);

    let light_cfg = Config::parse_from(["harness", "--theme", "light"]);
    assert_eq!(light_cfg.theme, crate::theme::Theme::Light);
}

#[test]
fn default_system_prompt_includes_safety_and_comment_rules() {
    let cfg = Config::parse_from(["harness"]);
    let prompt = cfg.resolved_system_prompt();
    assert!(
        prompt.contains("Never remove or override uncommitted work; stop and ask the user first.")
    );
    assert!(prompt.contains("Do not add comments to code unless the user requests them."));
    assert!(prompt.contains("Always use `rg` (ripgrep); use `grep` only when `rg` is unavailable."));
}

#[test]
fn parses_debug_flags() {
    let default_cfg = Config::parse_from(["harness"]);
    assert!(!default_cfg.debug);
    assert_eq!(default_cfg.resolved_debug_log_path(), None);

    let dbg_cfg = Config::parse_from(["harness", "--debug"]);
    assert!(dbg_cfg.debug);
    assert!(dbg_cfg.resolved_debug_log_path().is_some());

    let custom_cfg = Config::parse_from(["harness", "--debug-log", "/tmp/my-harness.log"]);
    assert_eq!(
        custom_cfg.resolved_debug_log_path(),
        Some(PathBuf::from("/tmp/my-harness.log"))
    );
}

#[test]
fn parses_upgrade_subcommand_and_no_update_check_flag() {
    let default_cfg = Config::parse_from(["harness"]);
    assert!(!default_cfg.no_update_check);

    let no_check_cfg = Config::parse_from(["harness", "--no-update-check"]);
    assert!(no_check_cfg.no_update_check);

    let upgrade_cfg = Config::parse_from([
        "harness",
        "update",
        "--check",
        "--version",
        "0.2.0",
        "--force",
    ]);
    match upgrade_cfg.command {
        Some(SubCommand::Upgrade(args)) => {
            assert!(args.check);
            assert_eq!(args.version.as_deref(), Some("0.2.0"));
            assert!(args.force);
        }
        other => panic!("Expected Upgrade subcommand, got {other:?}"),
    }
}

#[test]
fn parses_mcp_login_and_logout_subcommands() {
    let login_cfg = Config::parse_from([
        "harness",
        "mcp",
        "login",
        "github",
        "--no-browser",
        "--timeout",
        "45",
    ]);
    match login_cfg.command {
        Some(SubCommand::Mcp(McpArgs {
            command:
                Some(McpCommands::Login {
                    name,
                    no_browser,
                    timeout,
                }),
        })) => {
            assert_eq!(name, "github");
            assert!(no_browser);
            assert_eq!(timeout, 45);
        }
        other => panic!("Expected Mcp Login subcommand, got {other:?}"),
    }

    let logout_cfg = Config::parse_from(["harness", "mcp", "logout", "github"]);
    match logout_cfg.command {
        Some(SubCommand::Mcp(McpArgs {
            command: Some(McpCommands::Logout { name }),
        })) => {
            assert_eq!(name, "github");
        }
        other => panic!("Expected Mcp Logout subcommand, got {other:?}"),
    }
}

#[test]
fn parses_mcp_trust_and_untrust_subcommands() {
    let trust_cfg = Config::parse_from(["harness", "mcp", "trust", "github"]);
    match trust_cfg.command {
        Some(SubCommand::Mcp(McpArgs {
            command: Some(McpCommands::Trust { name }),
        })) => {
            assert_eq!(name, "github");
        }
        other => panic!("Expected Mcp Trust subcommand, got {other:?}"),
    }

    let untrust_cfg = Config::parse_from(["harness", "mcp", "untrust", "github"]);
    match untrust_cfg.command {
        Some(SubCommand::Mcp(McpArgs {
            command: Some(McpCommands::Untrust { name }),
        })) => {
            assert_eq!(name, "github");
        }
        other => panic!("Expected Mcp Untrust subcommand, got {other:?}"),
    }
}

#[test]
fn parses_no_agents_md_cli_flag() {
    let default_cfg = Config::parse_from(["harness"]);
    assert!(default_cfg.agents_md);

    let disabled_cfg = Config::parse_from(["harness", "--no-agents-md"]);
    assert!(!disabled_cfg.agents_md);
}

#[test]
fn detects_local_base_urls() {
    assert!(super::is_local_base_url("http://127.0.0.1:8080/v1"));
    assert!(super::is_local_base_url("http://localhost:11434/v1"));
    assert!(super::is_local_base_url("http://[::1]:8000/v1"));
    assert!(super::is_local_base_url("http://mybox.local:8080/v1"));
    assert!(!super::is_local_base_url("https://api.openai.com/v1"));
}

#[test]
fn validates_jobs_subcommand_actions_and_missing_id() {
    let list_cfg = Config::parse_from(["harness", "jobs", "list"]);
    let Some(SubCommand::Jobs(args)) = list_cfg.command else {
        panic!("expected jobs subcommand");
    };
    assert!(crate::headless::try_build_jobs_command(&args).is_ok());

    let bad_action = Config::parse_from(["harness", "jobs", "bogus"]);
    let Some(SubCommand::Jobs(args)) = bad_action.command else {
        panic!("expected jobs subcommand");
    };
    assert!(crate::headless::try_build_jobs_command(&args).is_err());

    let missing_id = Config::parse_from(["harness", "jobs", "log"]);
    let Some(SubCommand::Jobs(args)) = missing_id.command else {
        panic!("expected jobs subcommand");
    };
    assert!(crate::headless::try_build_jobs_command(&args).is_err());
}

#[test]
fn parses_sessions_subcommand_global_workdir_and_json_flag() {
    let list_cfg = Config::parse_from(["harness", "sessions", "list"]);
    assert!(matches!(
        list_cfg.command,
        Some(SubCommand::Sessions(SessionsArgs {
            command: Some(SessionsCommands::List)
        }))
    ));

    let rename_cfg = Config::parse_from(["harness", "sessions", "rename", "abc123", "My Title"]);
    match rename_cfg.command {
        Some(SubCommand::Sessions(SessionsArgs {
            command: Some(SessionsCommands::Rename { id, title }),
        })) => {
            assert_eq!(id, "abc123");
            assert_eq!(title, "My Title");
        }
        other => panic!("expected sessions rename, got {other:?}"),
    }

    let global_wd = Config::parse_from(["harness", "mcp", "list", "--workdir", "/tmp/work"]);
    assert_eq!(global_wd.workdir, Some(PathBuf::from("/tmp/work")));

    let json_cfg = Config::parse_from(["harness", "--goal", "test", "--json"]);
    assert!(json_cfg.json);
}
