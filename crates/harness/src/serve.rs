//! CLI handler for `harness serve` (daemon, pairing QR, token management, launchd install).

use std::net::SocketAddr;

use anyhow::{Context, Result};
use harness_agent::agent::ExecutionMode;
use harness_agent::config::Config;
use harness_server::auth::{PairingPayload, TokenStore};
use harness_server::launchd::{
    detect_tailscale_https_url, install_launchd_service, local_hostname, uninstall_launchd_service,
};
use harness_server::{run_server, ServeOptions};

use crate::parser::{ServeArgs, ServeCommands};

pub async fn run_serve_subcommand(args: &ServeArgs, config: Config) -> Result<()> {
    match &args.command {
        Some(ServeCommands::Pair { url }) => {
            let store = TokenStore::global()?;
            let token = store.load_or_create()?;
            let resolved_url = url
                .clone()
                .or_else(detect_tailscale_https_url)
                .unwrap_or_else(|| format!("http://{}", args.bind));
            let payload = PairingPayload::new(
                resolved_url.clone(),
                token.as_str().to_string(),
                local_hostname(),
            );
            let qr = payload.render_terminal_qr()?;
            println!("Scan this QR code in the Harness iOS app:\n");
            println!("{qr}");
            println!("Server URL : {resolved_url}");
            println!("Token file : {}", store.path().display());
            if resolved_url.starts_with("https://") {
                println!(
                    "\nEnsure Tailscale Serve is forwarding HTTPS to harness:\n  tailscale serve --bg --https=443 http://{}",
                    args.bind
                );
            } else {
                println!(
                    "\nTip: enable Tailscale HTTPS with:\n  tailscale serve --bg --https=443 http://{}\nThen re-run `harness serve pair`.",
                    args.bind
                );
            }
            Ok(())
        }
        Some(ServeCommands::Token { rotate }) => {
            let store = TokenStore::global()?;
            let token = if *rotate {
                store.rotate()?
            } else {
                store.load_or_create()?
            };
            println!("{}", token.as_str());
            Ok(())
        }
        Some(ServeCommands::Install) => {
            let plist = install_launchd_service(&args.bind, &args.roots)?;
            println!("Installed and loaded launchd service: {}", plist.display());
            println!("Next: expose over Tailscale with:");
            println!("  tailscale serve --bg --https=443 http://{}", args.bind);
            println!("Then pair your iPhone with:");
            println!("  harness serve pair");
            Ok(())
        }
        Some(ServeCommands::Uninstall) => {
            let plist = uninstall_launchd_service()?;
            println!("Unloaded and removed launchd service: {}", plist.display());
            Ok(())
        }
        None => {
            let bind: SocketAddr = args
                .bind
                .parse()
                .with_context(|| format!("Invalid --bind address '{}'", args.bind))?;
            let default_mode = if config.yolo_mode() {
                ExecutionMode::Yolo
            } else if config.auto_approve() {
                ExecutionMode::Auto
            } else {
                ExecutionMode::Confirm
            };
            let store = TokenStore::global()?;
            let _ = store.load_or_create()?;
            println!("harness serve listening on http://{bind}");
            if let Some(ts_url) = detect_tailscale_https_url() {
                println!("Tailscale URL: {ts_url} (via `tailscale serve --bg --https=443 http://{bind}`)");
            }
            println!("Pair your iPhone with: harness serve pair");
            run_server(ServeOptions {
                bind,
                workspace_roots: args.roots.clone(),
                default_mode,
                base_config: config,
                prevent_sleep: !args.no_caffeinate,
            })
            .await
        }
    }
}
