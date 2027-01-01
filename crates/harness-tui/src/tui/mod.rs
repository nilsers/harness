mod clipboard;
mod commands;
#[cfg(test)]
pub(crate) mod events;
#[cfg(not(test))]
mod events;
#[cfg(test)]
mod mention_tests;
#[cfg(test)]
mod test_support;

#[cfg(test)]
pub(crate) mod tests;
use std::num::NonZeroUsize;

use anyhow::Result;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    EventStream, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, supports_keyboard_enhancement, EnterAlternateScreen,
    LeaveAlternateScreen,
};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use std::io::{self, Stdout, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

use crate::markdown::IconMode;
use crate::theme::Theme;
use crate::ui;
use harness_agent::agent::{Agent, AgentEvent, AgentHandle, ExecutionMode};
use harness_agent::debug_log;
use harness_agent::herdr::{
    build_resume_argv, format_approval_message, HerdrReporter, HerdrResumeDefaults,
    HerdrSessionInfo, HerdrSnapshot, HerdrState, ResumeContext,
};
use harness_agent::model_limits::ModelBudgets;
use harness_agent::osc::{BlockedKind, Osc7501Reporter, Osc7577Reporter, OscStatus};
use harness_agent::prefs::PrefsStore;
pub use harness_agent::session::TranscriptItem;
use harness_agent::session::{Session, SessionStore};
use harness_agent::tasks::TaskStore;
use harness_providers::Provider;

use events::{
    dispatch_user_prompt, handle_agent_event, handle_key_event, handle_mouse_event,
    maybe_generate_session_title, try_attach_dropped_image_paste, ActiveTask,
};

pub use crate::mention::find_mention;
pub use crate::slash_commands::{matching_slash_commands, SlashCommandSpec, SLASH_COMMANDS};
use crate::state::{AgentStatus, ModelSelection, ScrollState, ToastLevel, UiState, VimMode};
#[cfg(test)]
pub use clipboard::CopyTarget;

pub struct TuiOptions {
    pub mcp: Arc<harness_agent::mcp::McpManager>,
    pub model: String,
    pub workdir: PathBuf,
    pub workdir_display: String,
    pub is_mlx: bool,
    pub mode: ExecutionMode,
    pub max_goal_iterations: Option<NonZeroUsize>,
    pub budgets: ModelBudgets,
    pub compact_message_count: usize,
    pub session_store: Option<SessionStore>,
    pub prefs_store: Option<PrefsStore>,
    pub base_url: String,
    pub initial_session: Option<Session>,
    pub theme: Theme,
    pub icon_mode: IconMode,
    pub check_for_updates: bool,
    pub herdr_resume_defaults: HerdrResumeDefaults,
    pub startup_warnings: Vec<String>,
    pub tasks_enabled: bool,
    pub mouse_capture: bool,
    pub initial_images: Vec<harness_agent::image::ImageAttachment>,
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter(mouse_capture: bool) -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)?;
        if mouse_capture {
            execute!(stdout, EnableMouseCapture)?;
        }
        if supports_keyboard_enhancement().unwrap_or(false) {
            let _ = execute!(
                stdout,
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            );
        }
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend)?;
        Ok(Self { terminal })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(
            self.terminal.backend_mut(),
            PopKeyboardEnhancementFlags,
            LeaveAlternateScreen,
            DisableMouseCapture,
            DisableBracketedPaste
        );
        let _ = self.terminal.show_cursor();
    }
}

fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        debug_log::log("panic", &format!("{info}"));
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            PopKeyboardEnhancementFlags,
            LeaveAlternateScreen,
            DisableMouseCapture,
            DisableBracketedPaste
        );
        prev(info);
    }));
}

pub async fn run<C: Provider + 'static>(agent: Agent<C>, opts: TuiOptions) -> Result<i32> {
    let exit_code = run_inner(agent, opts).await;
    exit_code
}

async fn run_inner<C: Provider + 'static>(mut agent: Agent<C>, opts: TuiOptions) -> Result<i32> {
    install_panic_hook();
    let mut guard = TerminalGuard::enter(opts.mouse_capture)?;
    let mut app = UiState::new(
        opts.model,
        opts.workdir_display,
        opts.is_mlx,
        opts.mode,
        opts.theme,
    );
    app.icon_mode = opts.icon_mode;
    app.tasks_enabled = opts.tasks_enabled;
    app.mouse_capture = opts.mouse_capture;
    let mut applied_mouse_capture = opts.mouse_capture;
    agent.set_tasks_enabled(opts.tasks_enabled);
    app.jobs_dir = Some(agent.jobs_dir());
    app.mcp = Some(opts.mcp);
    app.reasoning_effort = agent.reasoning_effort();
    app.system_prompt_tokens = agent.system_prompt_tokens();
    app.system_prompt_text = agent.system_prompt_text().to_string();
    app.max_goal_iterations = opts.max_goal_iterations;
    app.apply_budgets(opts.budgets);
    app.compact_message_count = opts.compact_message_count;
    app.session_store = opts.session_store;
    app.refresh_recent_sessions();
    app.prefs_store = opts.prefs_store;
    app.base_url = opts.base_url;
    if let Some(ref store) = app.prefs_store {
        if let Ok(prefs) = store.load() {
            if prefs.vim_mode == Some(true) {
                app.vim_mode = Some(VimMode::Insert);
            }
            if let Some(mode) = prefs.notify {
                app.notify_mode = mode;
            }
        }
    }
    if let Some(session) = opts.initial_session {
        app.apply_loaded_session(session);
        app.context_tokens = agent.context_tokens();
    }
    agent.bind_task_session(app.session.id.clone(), TaskStore::global().ok());
    agent.bind_decision_session(
        app.session.id.clone(),
        harness_agent::decisions::DecisionStore::global().ok(),
    );
    app.tasks = agent.tasks().clone();
    app.decisions_enabled = agent.decisions_enabled();
    app.decisions = agent.decisions().clone();
    if let Some(log_path) = debug_log::log_path() {
        app.debug_mode = true;
        app.show_toast(
            format!("Debug log: {}", log_path.display()),
            ToastLevel::Info,
        );
    }
    for warning in &opts.startup_warnings {
        app.push_transcript(TranscriptItem::Error(warning.clone()));
    }
    if let Some(first) = opts.startup_warnings.first() {
        app.show_toast(first.clone(), ToastLevel::Warning);
    }
    for img in opts.initial_images {
        let _ = app.attach_image(img);
    }

    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<AgentEvent>();
    let agent = AgentHandle::spawn(agent, event_tx.clone());
    app.agent = Some(agent.clone());
    let mut active_task: Option<ActiveTask> = None;

    let mut update_rx = if opts.check_for_updates {
        let (tx, rx) = mpsc::channel::<crate::upgrade::SemVer>(1);
        tokio::spawn(async move {
            if let Some(latest) = crate::upgrade::check_for_update_background().await {
                let _ = tx.send(latest).await;
            }
        });
        Some(rx)
    } else {
        None
    };

    let mut term_events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut needs_redraw = true;
    let mut herdr = HerdrReporter::from_env();
    let mut osc_status = Osc7501Reporter::enabled();
    let mut osc_resume = Osc7577Reporter::from_env();
    sync_terminal_integrations(
        &mut herdr,
        &mut osc_status,
        &mut osc_resume,
        guard.terminal.backend_mut(),
        &app,
        false,
        &opts.herdr_resume_defaults,
        &opts.workdir,
    );

    let mut should_relaunch = false;
    loop {
        if can_relaunch_for_upgrade(&app, &active_task) {
            if let Some(pending) = app.pending_snapshot_finish.take() {
                let _ = pending.await;
            }
            if app.session_dirty {
                let snapshot = agent.snapshot();
                app.persist_session(snapshot.log);
            }
            app.push_transcript(TranscriptItem::System(
                "Relaunching with updated binary…".to_string(),
            ));
            let palette = crate::theme::palette_for(app.theme);
            let _ = ui::draw(&mut guard.terminal, &mut app, &palette);
            should_relaunch = true;
            break;
        }

        if app.mouse_capture != applied_mouse_capture {
            if app.mouse_capture {
                let _ = execute!(guard.terminal.backend_mut(), EnableMouseCapture);
            } else {
                app.selection = None;
                let _ = execute!(guard.terminal.backend_mut(), DisableMouseCapture);
            }
            applied_mouse_capture = app.mouse_capture;
            needs_redraw = true;
        }

        if needs_redraw {
            let palette = crate::theme::palette_for(app.theme);
            ui::draw(&mut guard.terminal, &mut app, &palette)?;
            needs_redraw = false;
        }

        if app.should_quit {
            if let Some(pending) = app.pending_snapshot_finish.take() {
                let _ = pending.await;
            }
            if active_task.is_none() && app.session_dirty {
                let snapshot = agent.snapshot();
                app.persist_session(snapshot.log);
            }
            if let Some(task) = active_task.take() {
                task.abort();
            }
            break;
        }

        sync_terminal_integrations(
            &mut herdr,
            &mut osc_status,
            &mut osc_resume,
            guard.terminal.backend_mut(),
            &app,
            active_task.is_some(),
            &opts.herdr_resume_defaults,
            &opts.workdir,
        );

        tokio::select! {
            biased;
            Some(maybe_ev) = term_events.next() => {
                match maybe_ev {
                    Ok(Event::Key(key)) => {
                        let was_busy = active_task.is_some();
                        handle_key_event(
                            &mut app,
                            key,
                            &agent,
                            &event_tx,
                            &mut active_task,
                        )
                        .await;
                        drain_queued_after_key(
                            was_busy,
                            &mut app,
                            &agent,
                            &event_tx,
                            &mut active_task,
                        )
                        .await;
                        needs_redraw = true;
                    }
                    Ok(Event::Mouse(mouse)) => {
                        if handle_mouse_event(&mut app, mouse, &agent, &active_task).await {
                            needs_redraw = true;
                        }
                    }
                    Ok(Event::Paste(text)) => {
                        if handle_paste_event(&mut app, &text) {
                            needs_redraw = true;
                        }
                    }
                    Ok(Event::Resize(_, _)) => {
                        app.selection = None;
                        if let ScrollState::Manual(offset) = app.scroll_state {
                            let near_bottom = offset
                                .saturating_add(usize::from(app.transcript_viewport_height))
                                .saturating_add(2)
                                >= app.max_scroll;
                            if near_bottom {
                                app.scroll_to_bottom();
                            }
                        }
                        needs_redraw = true;
                    }
                    Err(e) => {
                        app.push_transcript(TranscriptItem::Error(format!(
                            "Terminal event error: {e}"
                        )));
                        needs_redraw = true;
                    }
                    _ => {}
                }
            }
            Some(ev) = event_rx.recv() => {
                let mut turn_finished = match ev {
                    harness_agent::agent::AgentEvent::UserShellDone {
                        task_gen,
                        command,
                        output,
                        success,
                        duration_ms,
                    } => {
                        events::handle_user_shell_done(
                            &mut app,
                            events::UserShellResult {
                                task_gen,
                                command,
                                output,
                                success,
                                duration_ms,
                            },
                            &agent,
                            &mut active_task,
                        )
                        .await
                    }
                    ev => handle_agent_event(&mut app, ev, &mut active_task),
                };
                for _ in 0..256 {
                    match event_rx.try_recv() {
                        Ok(harness_agent::agent::AgentEvent::UserShellDone {
                            task_gen,
                            command,
                            output,
                            success,
                            duration_ms,
                        }) => {
                            if events::handle_user_shell_done(
                                &mut app,
                                events::UserShellResult {
                                    task_gen,
                                    command,
                                    output,
                                    success,
                                    duration_ms,
                                },
                                &agent,
                                &mut active_task,
                            )
                            .await
                            {
                                turn_finished = true;
                            }
                        }
                        Ok(next_ev) => {
                            if handle_agent_event(&mut app, next_ev, &mut active_task) {
                                turn_finished = true;
                            }
                        }
                        Err(_) => break,
                    }
                }
                if turn_finished {
                    if let Some(pending) = app.pending_snapshot_finish.take() {
                        let _ = pending.await;
                    }
                    let snapshot = agent.snapshot();
                    app.session_cost = snapshot.session_cost;
                    app.persist_session(snapshot.log);
                    maybe_generate_session_title(&mut app, &agent);
                    if active_task.is_none() {
                        if let Some(next_prompt) = app.queued_messages.pop_front() {
                            dispatch_user_prompt(
                                &mut app,
                                next_prompt.text,
                                next_prompt.images,
                                &agent,
                                &event_tx,
                                &mut active_task,
                            )
                            .await;
                        }
                    }
                }
                needs_redraw = true;
            }
            maybe_update = async {
                match update_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                update_rx = None;
                if let Some(latest) = maybe_update {
                    let current = env!("CARGO_PKG_VERSION");
                    app.show_toast(
                        format!("Update available: v{current} → v{latest} (run /upgrade)"),
                        ToastLevel::Info,
                    );
                    needs_redraw = true;
                }
            }
            maybe_title = async {
                match app.title_rx.as_mut() {
                    Some(rx) => rx.await,
                    None => std::future::pending().await,
                }
            } => {
                app.title_rx = None;
                if let Ok((sid, raw)) = maybe_title {
                    if app.session.id == sid {
                        if let Some(title) = app.session.set_generated_title(&raw) {
                            harness_agent::debug_log::log(
                                "session.title",
                                &format!("generated title '{title}' for session {sid}"),
                            );
                            app.session_dirty = true;
                            if active_task.is_none() {
                                let snapshot = agent.snapshot();
                                app.persist_session(snapshot.log);
                            } else {
                                app.refresh_recent_sessions();
                            }
                            needs_redraw = true;
                        }
                    }
                }
            }
            maybe_models = async {
                match app.model_list_rx.as_mut() {
                    Some(rx) => rx.await,
                    None => std::future::pending().await,
                }
            } => {
                app.model_list_rx = None;
                if let Ok((provider_opt, result, refreshed_active)) = maybe_models {
                    app.apply_budgets(refreshed_active);
                    let same_endpoint = provider_opt.as_ref().is_none_or(|p| {
                        p.base_url.trim().trim_end_matches('/')
                            == app.base_url.trim().trim_end_matches('/')
                    });
                    match result {
                        Ok(mut entries) => {
                            let active_model = if same_endpoint {
                                if !entries.iter().any(|(id, _)| id == &app.model) {
                                    entries.insert(0, (app.model.clone(), refreshed_active));
                                }
                                app.model.clone()
                            } else {
                                String::new()
                            };
                            app.model_selection = Some(ModelSelection::with_provider_budgets(
                                entries,
                                active_model,
                                provider_opt,
                            ));
                        }
                        Err(err) => {
                            let label = provider_opt
                                .as_ref()
                                .map(|p| format!(" from {}", p.name))
                                .unwrap_or_default();
                            app.push_transcript(TranscriptItem::Error(format!(
                                "Failed to fetch models{label}: {err:#}"
                            )));
                            app.scroll_to_bottom();
                        }
                    }
                    needs_redraw = true;
                }
            }
            maybe_upgrade_done = async {
                match app.upgrade_rx.as_mut() {
                    Some(rx) => rx.await,
                    None => std::future::pending().await,
                }
            } => {
                app.upgrade_rx = None;
                match maybe_upgrade_done {
                    Ok(Ok(crate::upgrade::UpgradeOutcome::Upgraded { from, to, .. })) => {
                        app.push_transcript(TranscriptItem::System(format!(
                            "Upgraded from v{from} to v{to}. Relaunching…",
                        )));
                        app.upgrade_pending = true;
                    }
                    Ok(Ok(crate::upgrade::UpgradeOutcome::AlreadyUpToDate { current, .. })) => {
                        app.push_transcript(TranscriptItem::System(format!(
                            "You are up to date — v{current} is the latest.",
                        )));
                    }
                    Ok(Ok(crate::upgrade::UpgradeOutcome::UpdateAvailable { current, latest })) => {
                        app.push_transcript(TranscriptItem::System(format!(
                            "Update available: v{latest} (current v{current}).",
                        )));
                    }
                    Ok(Err(err)) => {
                        app.push_transcript(TranscriptItem::Error(format!(
                            "Upgrade failed: {err:#}",
                        )));
                    }
                    Err(_) => {
                        app.push_transcript(TranscriptItem::Error(
                            "Upgrade task terminated unexpectedly.".to_string(),
                        ));
                    }
                }
                app.scroll_to_bottom();
                needs_redraw = true;
            }
            _ = tick.tick() => {
                if app.expire_toast() {
                    needs_redraw = true;
                }
                if app
                    .last_esc_at
                    .is_some_and(|at| at.elapsed() >= crate::events::ESC_DOUBLE_PRESS_WINDOW)
                {
                    app.last_esc_at = None;
                }
                if matches!(
                    app.status,
                    AgentStatus::Thinking | AgentStatus::Streaming | AgentStatus::Executing(_, _)
                ) {
                    app.spinner_tick = (app.spinner_tick + 1) % ui::SPINNER_FRAMES.len();
                    needs_redraw = true;
                }
            }
        }
    }

    let (resume_session_id, resume_has_conversation) = (
        app.session.id.clone(),
        app.history.iter().any(|h| !h.trim().is_empty()),
    );
    if !should_relaunch {
        osc_status.clear(guard.terminal.backend_mut());
        osc_resume.clear(guard.terminal.backend_mut());
        herdr.release().await;
    }

    drop(guard);

    if should_relaunch {
        if let Some(ref mcp) = app.mcp {
            mcp.shutdown().await;
        }
        crate::upgrade::self_relaunch()?;
    } else {
        print_resume_hint(&resume_session_id, resume_has_conversation);
    }

    Ok(0)
}

pub(crate) fn can_relaunch_for_upgrade(app: &UiState, active_task: &Option<ActiveTask>) -> bool {
    app.upgrade_pending
        && active_task.is_none()
        && app.queued_messages.is_empty()
        && !app.has_blocking_modal()
        && app.title_rx.is_none()
}

pub(crate) async fn drain_queued_after_key(
    was_busy: bool,
    app: &mut UiState,
    agent: &AgentHandle,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
) -> bool {
    if was_busy
        && active_task.is_none()
        && matches!(app.status, AgentStatus::Idle)
        && !app.has_blocking_modal()
    {
        if let Some(next_prompt) = app.queued_messages.pop_front() {
            dispatch_user_prompt(
                app,
                next_prompt.text,
                next_prompt.images,
                agent,
                event_tx,
                active_task,
            )
            .await;
            return true;
        }
    }
    false
}

pub(crate) fn handle_paste_event(app: &mut UiState, text: &str) -> bool {
    let single = text.replace(['\r', '\n'], " ");
    // Respect exact modal priority order so paste never leaks behind a higher-priority overlay.
    if app.pending_approval.is_some() {
        return false;
    }
    if let Some(ref elicit) = app.pending_elicitation {
        if elicit.request.kind == harness_agent::mcp::types::ElicitKind::Form {
            app.insert_str(text);
            return true;
        }
        return false;
    }
    if app.show_help_modal
        || app.show_decisions_modal
        || app.show_system_prompt_modal
        || app.upgrade_selection.is_some()
        || app.effort_selection.is_some()
    {
        return false;
    }
    if let Some(ref mut sel) = app.provider_selection {
        if sel.filter.active {
            sel.filter.text.push_str(&single);
            sel.clamp_selection();
            true
        } else {
            false
        }
    } else if let Some(ref mut sel) = app.model_selection {
        if sel.filter.active {
            sel.filter.text.push_str(&single);
            sel.clamp_selection();
            true
        } else {
            false
        }
    } else if let Some(ref mut sel) = app.session_selection {
        if sel.filter.active {
            sel.filter.text.push_str(&single);
            sel.clamp_selection();
            true
        } else {
            false
        }
    } else if let Some(ref mut sel) = app.session_sidebar {
        if sel.filter.active {
            sel.filter.text.push_str(&single);
            sel.clamp_selection();
            true
        } else {
            false
        }
    } else if let Some(ref mut sel) = app.skill_selection {
        if sel.filter.active {
            sel.filter.text.push_str(&single);
            sel.clamp_selection();
            true
        } else {
            false
        }
    } else if let Some(ref mut sel) = app.mcp_selection {
        if sel.filter.active {
            sel.filter.text.push_str(&single);
            sel.clamp_selection();
            true
        } else {
            false
        }
    } else if !app.has_blocking_modal() {
        if app.search.active {
            app.search.query.push_str(&single);
            app.search.current_match = 0;
        } else if app.rename_mode.is_some() {
            app.insert_str(&single);
        } else if !try_attach_dropped_image_paste(app, text) {
            app.insert_str(text);
        }
        true
    } else {
        false
    }
}

fn print_resume_hint(session_id: &str, has_conversation: bool) {
    if !has_conversation {
        return;
    }
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let _ = writeln!(
        out,
        "Resume this session with: harness --resume {session_id}"
    );
}

#[allow(clippy::too_many_arguments)]
fn sync_terminal_integrations<W: Write>(
    herdr: &mut HerdrReporter,
    osc_status: &mut Osc7501Reporter,
    osc_resume: &mut Osc7577Reporter,
    writer: &mut W,
    app: &UiState,
    task_active: bool,
    defaults: &HerdrResumeDefaults,
    workdir: &Path,
) {
    let (herdr_state, osc_state) = if let Some(ref approval) = app.pending_approval {
        let msg = format_approval_message(approval.kind.clone(), &approval.command);
        (
            HerdrState::Blocked {
                message: Some(msg.clone()),
            },
            OscStatus::Blocked {
                kind: BlockedKind::Permission,
                msg: Some(msg),
            },
        )
    } else if task_active || !app.queued_messages.is_empty() {
        let msg = if app.tasks_enabled && task_active {
            app.tasks.current_item().map(|item| {
                format!(
                    "{}/{}: {}",
                    app.tasks.done_count(),
                    app.tasks.total(),
                    item.title
                )
            })
        } else {
            None
        };
        (HerdrState::Working, OscStatus::Working { msg })
    } else {
        (HerdrState::Idle, OscStatus::Idle)
    };

    let session_id = app.session_persisted.then_some(app.session.id.as_str());
    let effective_mode = match app.mode {
        ExecutionMode::Plan => app.pre_plan_mode,
        other => other,
    };
    let resume_argv = build_resume_argv(&ResumeContext {
        session_id,
        model: &app.model,
        is_mlx: app.is_mlx,
        base_url: &app.base_url,
        reasoning_effort: app.reasoning_effort,
        effective_mode,
        defaults,
    });

    osc_status.report(writer, osc_state);
    osc_resume.report(writer, &resume_argv, Some(workdir));

    herdr.report(HerdrSnapshot {
        state: herdr_state,
        session: HerdrSessionInfo {
            session_id: session_id.map(str::to_string),
            resume_argv,
        },
    });
}
