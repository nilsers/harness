use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

use harness_agent::agent::AgentEvent;
use harness_agent::mcp::oauth::DEFAULT_CALLBACK_TIMEOUT;
use harness_agent::session::TranscriptItem;

use crate::state::{PendingMcpAuth, UiState};

static NEXT_MCP_AUTH_ATTEMPT: AtomicU64 = AtomicU64::new(1);

pub(crate) fn start_mcp_login(
    app: &mut UiState,
    server_name: &str,
    open_browser: bool,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
) {
    let Some(ref mgr) = app.mcp.clone() else {
        app.push_transcript(TranscriptItem::Error(
            "MCP manager is not initialized.".to_string(),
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

    let attempt_id = NEXT_MCP_AUTH_ATTEMPT.fetch_add(1, Ordering::Relaxed);
    let name_owned = server_name.to_string();
    let (paste_tx, paste_rx) = mpsc::unbounded_channel::<String>();
    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<String>();

    app.pending_mcp_auth = Some(PendingMcpAuth {
        attempt_id,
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
            attempt_id,
            name: name_owned,
            result: res,
        });
    });
}
