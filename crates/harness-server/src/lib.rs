//! Persistent local daemon, REST/WebSocket server, and APNs notifier for Harness mobile clients.

pub mod auth;
pub mod launchd;
pub mod notify;
pub mod protocol;
pub mod router;
pub mod session_actor;
pub mod sleep_guard;
pub mod supervisor;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::net::TcpListener;

use harness_agent::agent::ExecutionMode;
use harness_agent::config::Config;
use harness_agent::image::AttachmentStore;
use harness_agent::session::SessionStore;

use crate::auth::TokenStore;
use crate::notify::{ApnsConfig, DeviceRegistry, NotifierHandle};
use crate::router::build_router;
use crate::sleep_guard::SleepGuard;
use crate::supervisor::{DaemonHandle, LiveAgentFactory, SupervisorConfig};

pub const DEFAULT_BIND_ADDR: &str = "127.0.0.1:7842";

pub struct ServeOptions {
    pub bind: SocketAddr,
    pub workspace_roots: Vec<PathBuf>,
    pub default_mode: ExecutionMode,
    pub base_config: Config,
    pub prevent_sleep: bool,
}

pub async fn run_server(opts: ServeOptions) -> Result<()> {
    let token_store = TokenStore::global()?;
    let token = token_store.load_or_create()?;
    let attachment_store = AttachmentStore::global()?;
    let device_registry = DeviceRegistry::global()?;
    let apns = ApnsConfig::from_env();
    let webhook = std::env::var("HARNESS_NOTIFY_WEBHOOK")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let notifier = NotifierHandle::spawn(apns, webhook, device_registry.clone());
    let sleep_guard = SleepGuard::new(opts.prevent_sleep);

    let roots = if opts.workspace_roots.is_empty() {
        default_workspace_roots()
    } else {
        opts.workspace_roots
    };

    let daemon = DaemonHandle::spawn(
        SupervisorConfig {
            workspace_roots: roots,
            default_mode: opts.default_mode,
            compact_message_count: opts.base_config.compact_message_count,
            session_store: SessionStore::global().ok(),
            attachment_store,
            device_registry,
            notifier,
            sleep_guard,
        },
        Arc::new(LiveAgentFactory::new(opts.base_config)),
    );

    let app = build_router(daemon.clone(), token);
    let listener = TcpListener::bind(opts.bind)
        .await
        .with_context(|| format!("Failed to bind harness server to {}", opts.bind))?;

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("harness server exited with error")?;

    daemon.shutdown().await;
    Ok(())
}

fn default_workspace_roots() -> Vec<PathBuf> {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let workspace = home.join("workspace");
        if workspace.is_dir() {
            return vec![workspace, home];
        }
        return vec![home];
    }
    std::env::current_dir().into_iter().collect()
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            let _ = sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
