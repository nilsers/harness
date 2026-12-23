//! CLI subcommands (mcp, code) that print results to stdout/stderr.

use std::sync::Arc;
use tokio::sync::mpsc;

pub async fn run_mcp_subcommand(
    mcp_args: &harness_agent::config::McpArgs,
    workdir: &std::path::Path,
    override_path: Option<&std::path::Path>,
    env_filter: Option<&str>,
    cred_store: Arc<harness_agent::mcp::oauth::CredentialStore>,
) -> i32 {
    use harness_agent::config::McpCommands;
    use harness_agent::mcp::config::{load_mcp_configs, HttpAuth, McpServerSpec};
    use harness_agent::mcp::McpManager;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::sync::oneshot;

    let default_list = McpCommands::List {
        server: None,
        tools: false,
        json: false,
    };
    match mcp_args.command.as_ref().unwrap_or(&default_list) {
        McpCommands::List {
            server,
            tools,
            json,
        } => {
            let manager = match McpManager::from_config_with_store(
                workdir,
                override_path,
                env_filter,
                cred_store,
            )
            .await
            {
                Ok(m) => m,
                Err(err) => {
                    eprintln!("Failed to load MCP configs: {err:#}");
                    return 1;
                }
            };
            let inv = manager.inventory().await;
            let mut exit_code = 0;
            if *json {
                if let Some(target) = server.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if let Some(detail) = inv.find_server(target) {
                        match serde_json::to_string_pretty(detail) {
                            Ok(s) => println!("{s}"),
                            Err(err) => {
                                eprintln!("Failed to serialize MCP server '{target}': {err}");
                                exit_code = 1;
                            }
                        }
                    } else if let Some(skipped) = inv.find_skipped(target) {
                        match serde_json::to_string_pretty(skipped) {
                            Ok(s) => println!("{s}"),
                            Err(err) => {
                                eprintln!("Failed to serialize MCP server '{target}': {err}");
                                exit_code = 1;
                            }
                        }
                    } else {
                        eprintln!("MCP server '{target}' not found.");
                        exit_code = 1;
                    }
                } else {
                    match serde_json::to_string_pretty(&inv) {
                        Ok(s) => println!("{s}"),
                        Err(err) => {
                            eprintln!("Failed to serialize MCP inventory: {err}");
                            exit_code = 1;
                        }
                    }
                }
            } else {
                let text = harness_agent::mcp::format_mcp_inventory(
                    &inv,
                    harness_agent::mcp::McpListFormatOptions {
                        cli_mode: true,
                        show_tools: *tools,
                        server_filter: server.as_deref(),
                    },
                );
                if let Some(target) = server.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if inv.find_server(target).is_none() && inv.find_skipped(target).is_none() {
                        eprintln!("{text}");
                        exit_code = 1;
                    } else {
                        println!("{text}");
                    }
                } else {
                    println!("{text}");
                }
            }
            manager.shutdown().await;
            exit_code
        }
        McpCommands::Login {
            name,
            no_browser,
            timeout,
        } => {
            let configs = match load_mcp_configs(workdir, override_path, None) {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("Failed to load MCP configs: {err:#}");
                    return 1;
                }
            };
            let target_name = name.trim();
            let Some(cfg) = configs.into_iter().find(|c| c.name == target_name) else {
                eprintln!("MCP server '{target_name}' not found in configuration.");
                return 1;
            };
            let trust_store = match harness_agent::mcp::oauth::TrustStore::global() {
                Ok(t) => t,
                Err(err) => {
                    eprintln!("Failed to open trust store: {err:#}");
                    return 1;
                }
            };
            let manager =
                McpManager::from_configs_with_stores(vec![cfg], cred_store, trust_store).await;
            let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<String>();
            let progress_task = tokio::spawn(async move {
                while let Some(msg) = progress_rx.recv().await {
                    println!("{msg}");
                }
            });

            let (paste_tx, paste_rx) = oneshot::channel::<String>();
            let stdin_task = tokio::spawn(async move {
                let mut lines = BufReader::new(tokio::io::stdin()).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let _ = paste_tx.send(trimmed.to_string());
                    break;
                }
            });

            let login_res = manager
                .login_server(
                    target_name,
                    !*no_browser,
                    Duration::from_secs((*timeout).max(5)),
                    Some(progress_tx),
                    Some(paste_rx),
                    None,
                )
                .await;
            stdin_task.abort();
            let _ = progress_task.await;
            manager.shutdown().await;

            match login_res {
                Ok(tool_count) => {
                    println!("Signed in to '{target_name}' ({tool_count} tools available).");
                    0
                }
                Err(err) => {
                    eprintln!("Failed to sign in to '{target_name}': {err:#}");
                    1
                }
            }
        }
        McpCommands::Logout { name } => {
            let configs = match load_mcp_configs(workdir, override_path, None) {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("Failed to load MCP configs: {err:#}");
                    return 1;
                }
            };
            let target_name = name.trim();
            let Some(cfg) = configs.into_iter().find(|c| c.name == target_name) else {
                eprintln!("MCP server '{target_name}' not found in configuration.");
                return 1;
            };
            match cfg.spec {
                McpServerSpec::Http {
                    url,
                    auth: HttpAuth::OAuth,
                    ..
                } => match cred_store.remove(&cfg.name, &url).await {
                    Ok(true) => {
                        println!("Signed out of '{target_name}'.");
                        0
                    }
                    Ok(false) => {
                        println!("No stored OAuth credentials for '{target_name}'.");
                        0
                    }
                    Err(err) => {
                        eprintln!("Failed to remove credentials for '{target_name}': {err:#}");
                        1
                    }
                },
                McpServerSpec::Http {
                    auth: HttpAuth::StaticHeader,
                    ..
                } => {
                    eprintln!(
                        "MCP server '{target_name}' uses a static Authorization header in mcp.json."
                    );
                    1
                }
                McpServerSpec::Stdio { .. } => {
                    eprintln!(
                        "MCP server '{target_name}' uses stdio transport and has no OAuth credentials."
                    );
                    1
                }
            }
        }
        McpCommands::Trust { name } => {
            let configs = match load_mcp_configs(workdir, override_path, None) {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("Failed to load MCP configs: {err:#}");
                    return 1;
                }
            };
            let target_name = name.trim();
            let Some(cfg) = configs.into_iter().find(|c| c.name == target_name) else {
                eprintln!("MCP server '{target_name}' not found in configuration.");
                return 1;
            };
            if cfg.source.trusted_by_default() {
                println!(
                    "MCP server '{target_name}' comes from the global config and is already trusted."
                );
                return 0;
            }
            let trust_store = match harness_agent::mcp::oauth::TrustStore::global() {
                Ok(t) => t,
                Err(err) => {
                    eprintln!("Failed to open trust store: {err:#}");
                    return 1;
                }
            };
            let fingerprint = harness_agent::mcp::config::server_fingerprint(&cfg);
            match trust_store.trust(&cfg.name, &fingerprint).await {
                Ok(()) => println!(
                    "Trusted MCP server '{target_name}' — its process may launch on the next run."
                ),
                Err(err) => {
                    eprintln!("Failed to store trust for '{target_name}': {err:#}");
                    return 1;
                }
            }
            0
        }
        McpCommands::Untrust { name } => {
            let trust_store = match harness_agent::mcp::oauth::TrustStore::global() {
                Ok(t) => t,
                Err(err) => {
                    eprintln!("Failed to open trust store: {err:#}");
                    return 1;
                }
            };
            let target_name = name.trim();
            match trust_store.untrust(target_name).await {
                Ok(true) => {
                    println!(
                        "Removed trust for MCP server '{target_name}' — its process will not launch automatically until trusted again."
                    );
                    0
                }
                Ok(false) => {
                    println!("No stored trust record for MCP server '{target_name}'.");
                    0
                }
                Err(err) => {
                    eprintln!("Failed to remove trust for '{target_name}': {err:#}");
                    1
                }
            }
        }
    }
}

pub async fn run_code_subcommand(
    args: &harness_agent::config::CodeArgs,
    workdir: &std::path::Path,
    max_output_bytes: usize,
) -> i32 {
    use harness_agent::code::format as code_format;
    use harness_agent::code::CodeWorkspace;
    use harness_agent::config::CodeCommands;

    let ws = CodeWorkspace::with_options(
        workdir.to_path_buf(),
        args.backend.into(),
        args.scip_index.clone(),
    );
    let json = args.json;
    let result: Result<String, String> = match &args.command {
        CodeCommands::Status => {
            let status = ws.status();
            Ok(match json {
                true => code_format::to_json_pretty(&status),
                false => code_format::format_status(&status),
            })
        }
        CodeCommands::Map { path, limit } => match ws.map(path.as_deref(), *limit) {
            Ok(map) => Ok(match json {
                true => code_format::to_json_pretty(&map),
                false => code_format::format_repo_map(&map),
            }),
            Err(err) => Err(format!("{err:#}")),
        },
        CodeCommands::Outline { file, limit } => match ws.outline(file, *limit) {
            Ok(outline) => Ok(match json {
                true => code_format::to_json_pretty(&outline),
                false => code_format::format_outline(&outline),
            }),
            Err(err) => Err(format!("{err:#}")),
        },
        CodeCommands::Show { target, max_lines } => {
            let parsed = match harness_agent::code::targets::parse_show_target(target) {
                Some(parsed) => parsed,
                None => {
                    return {
                        eprintln!(
                            "invalid show target '{target}': expected file:symbol or file:line"
                        );
                        1
                    };
                }
            };
            let selector = match parsed.1 {
                harness_agent::code::targets::CodeShowTarget::Line(line) => {
                    harness_agent::code::model::ShowSelector::Line(line)
                }
                harness_agent::code::targets::CodeShowTarget::Symbol(symbol) => {
                    harness_agent::code::model::ShowSelector::Symbol(symbol)
                }
            };
            match ws.show(&parsed.0, &selector, *max_lines) {
                Ok(slice) => Ok(match json {
                    true => code_format::to_json_pretty(&slice),
                    false => code_format::format_symbol_slice(&slice),
                }),
                Err(err) => Err(format!("{err:#}")),
            }
        }
        CodeCommands::Search { query, limit } => match ws.search(query, *limit) {
            Ok(result) => Ok(match json {
                true => code_format::to_json_pretty(&result),
                false => code_format::format_search(&result),
            }),
            Err(err) => Err(format!("{err:#}")),
        },
        CodeCommands::Def { target } => {
            let target = match harness_agent::code::targets::parse_locate_target(target) {
                Some(harness_agent::code::targets::CodeLocateTarget::Location {
                    path,
                    line,
                    col,
                }) => harness_agent::code::model::DefTarget::Location { path, line, col },
                Some(_) => harness_agent::code::model::DefTarget::Symbol(target.to_string()),
                None => harness_agent::code::model::DefTarget::Symbol(target.to_string()),
            };
            match ws.def(&target) {
                Ok(result) => Ok(match json {
                    true => code_format::to_json_pretty(&result),
                    false => code_format::format_def(&result),
                }),
                Err(err) => Err(format!("{err:#}")),
            }
        }
        CodeCommands::Refs {
            target,
            role,
            limit,
        } => match ws.refs(target, (*role).into(), *limit) {
            Ok(result) => Ok(match json {
                true => code_format::to_json_pretty(&result),
                false => code_format::format_refs(&result),
            }),
            Err(err) => Err(format!("{err:#}")),
        },
        CodeCommands::Impls { target, limit } => match ws.impls(target, *limit) {
            Ok(result) => Ok(match json {
                true => code_format::to_json_pretty(&result),
                false => code_format::format_impls(&result),
            }),
            Err(err) => Err(format!("{err:#}")),
        },
        CodeCommands::Check { files } => match ws.check(files) {
            Ok(result) => {
                let text = match json {
                    true => code_format::to_json_pretty(&result),
                    false => code_format::format_syntax_check(&result),
                };
                Ok(text)
            }
            Err(err) => Err(format!("{err:#}")),
        },
        CodeCommands::Index {
            indexer,
            timeout,
            out,
            list_indexers,
            incremental,
        } => {
            if *list_indexers {
                let detected = harness_agent::code::scip::indexer::detect_indexers(workdir);
                let custom = harness_agent::code::scip::indexer::custom_indexers(workdir);
                let text = code_format::format_indexer_list(&detected, &custom);
                return emit_code_text(&text, json, max_output_bytes);
            }
            let opts = harness_agent::code::scip::indexer::IndexRunOptions {
                indexer: indexer.clone(),
                timeout_secs: *timeout,
                out: out.clone(),
                strategy: if *incremental {
                    harness_agent::code::scip::indexer::Strategy::ReindexOnSourceChange
                } else {
                    harness_agent::code::scip::indexer::Strategy::FullOnly
                },
            };
            match harness_agent::code::scip::indexer::run_indexers(workdir, opts).await {
                Ok(report) => {
                    let text = code_format::format_index_run_report(&report);
                    return emit_code_text(&text, json, max_output_bytes);
                }
                Err(err) => return emit_code_err(&format!("{err:#}")),
            }
        }
    };
    match result {
        Ok(text) => emit_code_text(&text, json, max_output_bytes),
        Err(err) => emit_code_err(&err),
    }
}

fn emit_code_text(text: &str, _json: bool, max_output_bytes: usize) -> i32 {
    use harness_agent::tool::truncate_output;
    println!("{}", truncate_output(text, max_output_bytes));
    0
}

fn emit_code_err(err: &str) -> i32 {
    eprintln!("code error: {err}");
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_agent::config::{McpArgs, McpCommands};
    use harness_agent::mcp::oauth::CredentialStore;

    #[tokio::test]
    async fn mcp_list_subcommand_handles_json_and_missing_server() {
        let dir = std::env::temp_dir().join(format!("harness_cli_mcp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        if let Err(err) = std::fs::create_dir_all(&dir) {
            panic!("mkdir: {err}");
        }
        let override_file = dir.join("mcp.json");
        if let Err(err) = std::fs::write(
            &override_file,
            r#"{"mcpServers": {"disabled_one": {"command": "true", "disabled": true}}}"#,
        ) {
            panic!("write: {err}");
        }
        let cred_store = CredentialStore::with_path(dir.join("auth.json"));

        let ok_code = run_mcp_subcommand(
            &McpArgs {
                command: Some(McpCommands::List {
                    server: None,
                    tools: false,
                    json: true,
                }),
            },
            &dir,
            Some(&override_file),
            None,
            Arc::clone(&cred_store),
        )
        .await;
        assert_eq!(ok_code, 0);

        let skipped_code = run_mcp_subcommand(
            &McpArgs {
                command: Some(McpCommands::List {
                    server: Some("disabled_one".to_string()),
                    tools: false,
                    json: false,
                }),
            },
            &dir,
            Some(&override_file),
            None,
            Arc::clone(&cred_store),
        )
        .await;
        assert_eq!(skipped_code, 0);

        let missing_code = run_mcp_subcommand(
            &McpArgs {
                command: Some(McpCommands::List {
                    server: Some("missing_srv".to_string()),
                    tools: false,
                    json: false,
                }),
            },
            &dir,
            Some(&override_file),
            None,
            cred_store,
        )
        .await;
        assert_eq!(missing_code, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
