//! Key/mouse event dispatch and user-prompt launching.

use crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use harness_agent::agent::{AgentEvent, AgentHandle, CancelToken};
use harness_agent::image::{has_image_extension, resolve_image_path, ImageAttachment};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

static NEXT_TASK_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(crate) fn next_task_gen() -> u64 {
    NEXT_TASK_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(crate) enum ActiveTask {
    Turn {
        cancel: CancelToken,
        track_snapshot: bool,
    },
    Background {
        handle: JoinHandle<()>,
        task_gen: u64,
    },
}

impl ActiveTask {
    pub(crate) fn abort(&self) {
        match self {
            ActiveTask::Turn { cancel, .. } => cancel.cancel(),
            ActiveTask::Background { handle, .. } => handle.abort(),
        }
    }
}
use harness_agent::session::{build_session_title_prompt, TranscriptItem};

use crate::mention::{candidates_for, find_mention, MentionMatches};
use crate::state::{AgentStatus, MouseClick, MouseSelection, SkillModalView, ToastLevel, UiState};

mod agent;
pub(crate) mod cancel;
mod completions;
mod main_key;
mod modals;
mod mouse;
pub(in crate::tui) mod pickers;
mod pickers_keys;
mod reducer;
mod rename;
mod vim;

use cancel::handle_cancel_key;
use completions::handle_completion_keys;
use main_key::{handle_main_key, reduce_cursor_edit, reduce_plain_edit};
use pickers::handle_upgrade_selection_key;
use pickers_keys::handle_picker_keys;
use reducer::{reduce_key, KeyEffect};
use rename::handle_rename_keys;

use mouse::classify_click;
use vim::handle_vim_normal_key;

pub(crate) use agent::{
    handle_agent_event, handle_user_shell_done, load_selected_session, UserShellResult,
};
use modals::{
    handle_approval_key, handle_decisions_modal_key, handle_elicitation_key, handle_help_modal_key,
    handle_search_key, handle_system_prompt_modal_key,
};

pub(super) fn try_intercept_oauth_callback_paste(app: &mut UiState, input: &str) -> bool {
    let Some(ref pending) = app.pending_mcp_auth else {
        return false;
    };
    let trimmed = input.trim();
    if !looks_like_oauth_callback_paste(trimmed) {
        return false;
    }
    let name = pending.server_name.clone();
    if let Some(ref tx) = pending.paste_tx {
        if tx.send(trimmed.to_string()).is_ok() {
            app.push_transcript(TranscriptItem::System(format!(
                "Submitted pasted OAuth redirect URL for '{name}'…"
            )));
            app.scroll_to_bottom();
            return true;
        }
    }
    // Always swallow an OAuth callback URL while sign-in is pending so secret
    // authorization codes never leak into queued_messages, history, or the LLM
    // if the loopback listener already received a code and closed `paste_rx`.
    app.push_transcript(TranscriptItem::System(format!(
        "OAuth sign-in for '{name}' is already completing; ignored pasted redirect URL."
    )));
    app.scroll_to_bottom();
    true
}

pub(super) async fn dispatch_user_prompt(
    app: &mut UiState,
    input: String,
    images: Vec<ImageAttachment>,
    agent: &AgentHandle,
    _event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
) {
    if try_intercept_oauth_callback_paste(app, &input) {
        return;
    }

    app.history.push(input.clone());
    app.history_idx = None;
    app.turn_count += 1;
    app.turn_started_at = Some(std::time::Instant::now());
    if images.is_empty() {
        app.push_transcript(TranscriptItem::User(input.clone()));
    } else {
        app.push_transcript(TranscriptItem::UserWithImages {
            text: input.clone(),
            images: images.clone(),
        });
    }
    let needs_title = app.session.title_source == harness_agent::session::TitleSource::None;
    app.session
        .set_title_from_prompt_or_images_if_default(&input, &images);
    if let Some(prev) = app.pending_snapshot_finish.take() {
        let _ = prev.await;
    }
    if let Some(store) = app.snapshots.clone() {
        let label = if !input.trim().is_empty() {
            input
                .trim()
                .lines()
                .next()
                .unwrap_or("turn")
                .chars()
                .take(200)
                .collect::<String>()
        } else if let Some(first) = images.first() {
            format!("image: {}", first.label)
                .chars()
                .take(200)
                .collect::<String>()
        } else {
            "turn".to_string()
        };
        let _ = tokio::task::spawn_blocking(move || {
            store.checkpoint_turn(&label);
        })
        .await;
    }
    if needs_title {
        app.request_title_generation();
    }
    app.session_dirty = true;
    app.scroll_to_bottom();
    app.set_status(AgentStatus::Thinking);

    let cancel = agent.submit_turn(input, images);
    *active_task = Some(ActiveTask::Turn {
        cancel,
        track_snapshot: true,
    });
}

pub(crate) fn attach_image_from_path(
    app: &mut UiState,
    raw_path: &str,
) -> Result<ImageAttachment, String> {
    let Some(ref store) = app.attachment_store else {
        return Err("Attachment storage is unavailable".to_string());
    };
    let att = store
        .ingest_file(std::path::Path::new(raw_path), &app.workdir)
        .map_err(|e| format!("{e:#}"))?;
    match app.attach_image(att.clone()) {
        Ok(true) => {
            app.show_toast(
                format!("Attached {}", att.format_badge()),
                ToastLevel::Success,
            );
            Ok(att)
        }
        Ok(false) => {
            app.show_toast(
                format!("{} is already attached", att.label),
                ToastLevel::Info,
            );
            Ok(att)
        }
        Err(msg) => {
            app.show_toast(&msg, ToastLevel::Warning);
            Err(msg)
        }
    }
}

pub(crate) fn attach_from_clipboard(app: &mut UiState) {
    use super::clipboard::{read_clipboard_image_or_files, ClipboardPasteItem};

    match read_clipboard_image_or_files() {
        Ok(Some(ClipboardPasteItem::Image { bytes, label })) => {
            let Some(ref store) = app.attachment_store else {
                app.show_toast("Attachment storage is unavailable", ToastLevel::Warning);
                return;
            };
            match store.ingest_bytes(&bytes, &label) {
                Ok(att) => match app.attach_image(att.clone()) {
                    Ok(true) => {
                        app.show_toast(
                            format!("Attached {}", att.format_badge()),
                            ToastLevel::Success,
                        );
                    }
                    Ok(false) => {
                        app.show_toast("Clipboard image is already attached", ToastLevel::Info);
                    }
                    Err(msg) => app.show_toast(msg, ToastLevel::Warning),
                },
                Err(err) => {
                    app.show_toast(
                        format!("Invalid clipboard image: {err:#}"),
                        ToastLevel::Warning,
                    );
                }
            }
        }
        Ok(Some(ClipboardPasteItem::FilePaths(paths))) => {
            let all_images = !paths.is_empty() && paths.iter().all(|p| has_image_extension(p));
            if all_images {
                for p in paths {
                    let _ = attach_image_from_path(app, &p.to_string_lossy());
                }
            } else {
                let joined: Vec<String> = paths
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                app.insert_str(&joined.join(" "));
            }
        }
        Ok(None) => {
            if harness_agent::browser::is_remote_terminal_session() {
                app.show_toast(
                    "No host clipboard image — paste text with Cmd+V / Ctrl+Shift+V or attach with /image <path>",
                    ToastLevel::Info,
                );
            } else {
                app.show_toast("Clipboard does not contain an image", ToastLevel::Info);
            }
        }
        Err(err) => {
            app.show_toast(
                format!("Clipboard read failed: {err:#}"),
                ToastLevel::Warning,
            );
        }
    }
}

/// If `pasted` is dropped/pasted into an empty input and every line resolves
/// to an existing image file, attach them instead of inserting raw escaped paths.
pub(crate) fn try_attach_dropped_image_paste(app: &mut UiState, pasted: &str) -> bool {
    if !app.input.trim().is_empty() {
        return false;
    }
    let lines: Vec<&str> = pasted
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return false;
    }
    let mut resolved_paths = Vec::with_capacity(lines.len());
    for line in &lines {
        let Ok(resolved) = resolve_image_path(line, &app.workdir) else {
            return false;
        };
        if !resolved.is_file() || !has_image_extension(&resolved) {
            return false;
        }
        resolved_paths.push(resolved);
    }
    for path in resolved_paths {
        let _ = attach_image_from_path(app, &path.to_string_lossy());
    }
    true
}

pub(super) async fn dispatch_user_shell(
    app: &mut UiState,
    command: String,
    agent: &AgentHandle,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
) {
    app.history.push(format!("!{command}"));
    app.history_idx = None;
    app.push_transcript(TranscriptItem::User(format!("!{command}")));
    app.session_dirty = true;
    app.scroll_to_bottom();
    app.set_status(AgentStatus::Executing(
        harness_agent::tool::ToolRoute::Builtin(harness_agent::tool::ToolKind::Bash),
        command.clone(),
    ));
    let snap = agent.snapshot();
    let (workdir, timeout_secs, max_output_bytes, extra_path_dirs, jobs_dir) = (
        snap.workdir,
        snap.default_timeout,
        snap.budgets.max_output_bytes,
        snap.extra_path_dirs,
        snap.jobs_dir,
    );
    let tx_clone = event_tx.clone();
    let task_gen = next_task_gen();
    let handle = tokio::spawn(async move {
        let started = std::time::Instant::now();
        let result = harness_agent::tool::execute_bash_with_options(
            &command,
            &workdir,
            harness_agent::tool::BashExecOptions {
                timeout_secs,
                max_output_bytes,
                extra_path_dirs,
                chunk_tx: None,
                jobs_dir: Some(jobs_dir),
                kill_process_group_on_drop: true,
                promote_on_timeout: false,
                cancel: None,
            },
        )
        .await;
        let (output, success) = match result {
            Ok(output) => {
                let success = !output.timed_out && output.exit_code == Some(0);
                (output, success)
            }
            Err(err) => (
                harness_agent::tool::ToolOutput {
                    exit_code: None,
                    timed_out: false,
                    stdout: String::new(),
                    stderr: format!("{err:#}"),
                    promoted_job_id: None,
                },
                false,
            ),
        };
        let _ = tx_clone.send(AgentEvent::UserShellDone {
            task_gen,
            command,
            output,
            success,
            duration_ms: started.elapsed().as_millis() as u64,
        });
    });
    *active_task = Some(ActiveTask::Background { handle, task_gen });
}

fn looks_like_oauth_callback_paste(trimmed: &str) -> bool {
    if trimmed.contains(char::is_whitespace) {
        return false;
    }
    let is_loopback_http = trimmed.starts_with("http://127.0.0.1")
        || trimmed.starts_with("http://localhost")
        || trimmed.starts_with("http://[::1]");
    let has_oauth_params =
        trimmed.contains("code=") || trimmed.contains("error=") || trimmed.contains("/callback?");
    is_loopback_http && has_oauth_params
}
pub(super) fn is_complete_slash_command(input: &str) -> bool {
    let trimmed = input.trim();
    if !trimmed.starts_with('/') {
        return false;
    }
    let name = trimmed.split_whitespace().next().unwrap_or("");
    name.len() > 1 && !name[1..].contains('/')
}
pub(crate) fn refresh_mention(app: &mut UiState) -> Option<MentionMatches> {
    if app.mention_dismissed {
        return None;
    }
    let mention = find_mention(&app.input, app.cursor)?;
    let matches = app
        .mention_cache
        .as_ref()
        .filter(|(cached, _)| *cached == mention.query)
        .map(|(_, candidates)| MentionMatches {
            token_start: mention.token_start,
            query: mention.query.clone(),
            candidates: candidates.clone(),
        });
    if let Some(matches) = matches {
        if matches.candidates.is_empty() {
            return None;
        }
        app.mention_selected = app.mention_selected.min(matches.candidates.len() - 1);
        return Some(matches);
    }
    let candidates = candidates_for(&app.workdir, &mention.query);
    app.mention_cache = Some((mention.query.clone(), candidates.clone()));
    app.mention_selected = 0;
    if candidates.is_empty() {
        return None;
    }
    Some(MentionMatches {
        token_start: mention.token_start,
        query: mention.query,
        candidates,
    })
}

fn apply_mention_completion(
    app: &mut UiState,
    mention: &MentionMatches,
    candidate: &std::path::Path,
) {
    let rel = candidate
        .strip_prefix(&app.workdir)
        .unwrap_or(candidate)
        .to_string_lossy()
        .replace('\\', "/");
    let is_dir = std::fs::metadata(candidate)
        .map(|m| m.is_dir())
        .unwrap_or(false);
    let mut inserted = rel;
    if is_dir {
        inserted.push('/');
    } else {
        inserted.push(' ');
    }
    let token_end = mention.token_start + 1 + mention.query.chars().count();
    let chars: Vec<char> = app.input.chars().collect();
    let start_byte = char_byte_index(&chars, mention.token_start);
    let end_byte = char_byte_index(&chars, token_end);
    app.input.replace_range(start_byte..end_byte, &inserted);
    app.cursor = mention.token_start + inserted.chars().count();
    app.mention_selected = 0;
    app.mention_cache = None;
}

fn char_byte_index(chars: &[char], idx: usize) -> usize {
    chars[..idx].iter().map(|c| c.len_utf8()).sum()
}

pub(crate) async fn handle_key_event(
    app: &mut UiState,
    key: KeyEvent,
    agent: &AgentHandle,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
) {
    let effect = reduce_key(app, key, active_task.is_some());
    apply_key_effect(app, effect, key, agent, event_tx, active_task).await;
}

async fn apply_key_effect(
    app: &mut UiState,
    effect: KeyEffect,
    key: KeyEvent,
    agent: &AgentHandle,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
) {
    match effect {
        KeyEffect::CopySelection => {
            if let Some(sel) = app.selection.filter(|s| s.anchor != s.focus) {
                let text = app.extract_selection_text(sel);
                if !text.trim().is_empty() {
                    app.selection = None;
                    app.copy_text_with_label("selection", text);
                }
            }
        }
        KeyEffect::Cancel => handle_cancel_key(app, key, event_tx, active_task),
        KeyEffect::Approval => handle_approval_key(app, key),
        KeyEffect::Elicitation => handle_elicitation_key(app, key),
        KeyEffect::Help => handle_help_modal_key(app, key),
        KeyEffect::Decisions => handle_decisions_modal_key(app, key),
        KeyEffect::SystemPrompt => handle_system_prompt_modal_key(app, key),
        KeyEffect::Upgrade => {
            if handle_upgrade_selection_key(&mut app.upgrade_selection, key) {
                if app.upgrade_rx.is_some() || app.upgrade_pending {
                    app.show_toast("Upgrade already in progress", ToastLevel::Warning);
                } else {
                    app.push_transcript(TranscriptItem::System(
                        "Downloading and installing update…".to_string(),
                    ));
                    app.scroll_to_bottom();
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    tokio::spawn(async move {
                        let result = crate::upgrade::run_upgrade(false, None, false).await;
                        let _ = tx.send(result);
                    });
                    app.upgrade_rx = Some(rx);
                }
            }
        }
        KeyEffect::Picker => {
            handle_picker_keys(app, key, agent, event_tx, active_task).await;
        }
        KeyEffect::Search => handle_search_key(app, key),
        KeyEffect::Rename => {
            handle_rename_keys(app, key, agent, event_tx, active_task).await;
        }
        KeyEffect::Vim => {
            if handle_vim_normal_key(app, key) {
                return;
            }
            if !handle_completion_keys(app, key, agent, event_tx, active_task).await {
                handle_main_key(app, key, agent, event_tx, active_task).await;
            }
        }
        KeyEffect::Completion => {
            if !handle_completion_keys(app, key, agent, event_tx, active_task).await {
                handle_main_key(app, key, agent, event_tx, active_task).await;
            }
        }
        KeyEffect::Main => handle_main_key(app, key, agent, event_tx, active_task).await,
    }
}

pub(super) async fn handle_mouse_event(
    app: &mut UiState,
    mouse: MouseEvent,
    agent: &AgentHandle,
    active_task: &Option<ActiveTask>,
) -> bool {
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            if app.pending_approval.is_some() || app.pending_elicitation.is_some() {
                app.approval_scroll = app.approval_scroll.saturating_sub(2);
            } else if app.show_help_modal {
                app.help_scroll = app.help_scroll.saturating_sub(2);
            } else if app.show_decisions_modal {
                app.decisions_scroll = app.decisions_scroll.saturating_sub(2);
            } else if app.show_system_prompt_modal {
                app.system_prompt_scroll = app.system_prompt_scroll.saturating_sub(2);
            } else if let Some(ref mut sel) = app.provider_selection {
                if sel.selected_index > 0 {
                    sel.selected_index -= 1;
                }
            } else if let Some(ref mut sel) = app.model_selection {
                if sel.selected_index > 0 {
                    sel.selected_index -= 1;
                }
            } else if let Some(ref mut sel) = app.session_selection {
                if sel.selected_index > 0 {
                    sel.selected_index -= 1;
                }
            } else if let Some(ref mut sel) = app.session_sidebar {
                if sel.selected_index > 0 {
                    sel.selected_index -= 1;
                }
            } else if let Some(ref mut sel) = app.skill_selection {
                match sel.view {
                    SkillModalView::Detail { ref mut scroll } => {
                        *scroll = scroll.saturating_sub(2);
                    }
                    SkillModalView::List => {
                        if sel.selected_index > 0 {
                            sel.selected_index -= 1;
                        }
                    }
                }
            } else if !app.has_blocking_modal() {
                app.last_click_at = None;
                app.scroll_up(1);
            }
            true
        }
        MouseEventKind::ScrollDown => {
            if app.pending_approval.is_some() || app.pending_elicitation.is_some() {
                app.approval_scroll = app.approval_scroll.saturating_add(2);
            } else if app.show_help_modal {
                app.help_scroll = app.help_scroll.saturating_add(2);
            } else if app.show_decisions_modal {
                app.decisions_scroll = app.decisions_scroll.saturating_add(2);
            } else if app.show_system_prompt_modal {
                app.system_prompt_scroll = app.system_prompt_scroll.saturating_add(2);
            } else if let Some(ref mut sel) = app.provider_selection {
                let len = sel.filtered_providers().len();
                if sel.selected_index + 1 < len {
                    sel.selected_index += 1;
                }
            } else if let Some(ref mut sel) = app.model_selection {
                let len = sel.filtered_models().len();
                if sel.selected_index + 1 < len {
                    sel.selected_index += 1;
                }
            } else if let Some(ref mut sel) = app.session_selection {
                let len = sel.filtered_sessions().len();
                if sel.selected_index + 1 < len {
                    sel.selected_index += 1;
                }
            } else if let Some(ref mut sel) = app.session_sidebar {
                let len = sel.filtered_sessions().len();
                if sel.selected_index + 1 < len {
                    sel.selected_index += 1;
                }
            } else if let Some(ref mut sel) = app.skill_selection {
                match sel.view {
                    SkillModalView::Detail { ref mut scroll } => {
                        *scroll = scroll.saturating_add(2);
                    }
                    SkillModalView::List => {
                        let len = sel.filtered_skills().len();
                        if sel.selected_index + 1 < len {
                            sel.selected_index += 1;
                        }
                    }
                }
            } else if !app.has_blocking_modal() {
                app.last_click_at = None;
                app.scroll_down(1);
            }
            true
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if app.has_blocking_modal() {
                return false;
            }
            let click = classify_click(app, mouse.column, mouse.row);
            if let Some(pill) = app.jump_pill_area {
                if UiState::rect_contains(pill, mouse.column, mouse.row) {
                    app.scroll_to_bottom();
                    return true;
                }
            }
            if let Some(bar) = app.tasks_bar_area {
                if UiState::rect_contains(bar, mouse.column, mouse.row) {
                    app.show_tasks_drawer = !app.show_tasks_drawer;
                    return true;
                }
            }
            if let Some(sb_area) = app.sidebar_area {
                if UiState::rect_contains(sb_area, mouse.column, mouse.row) {
                    if let Some((_, filtered_idx)) = app
                        .sidebar_item_rects
                        .iter()
                        .find(|(r, _)| UiState::rect_contains(*r, mouse.column, mouse.row))
                        .copied()
                    {
                        let chosen_id = app.session_sidebar.as_ref().and_then(|sel| {
                            sel.filtered_sessions()
                                .get(filtered_idx)
                                .map(|s| s.id.clone())
                        });
                        if let Some(id) = chosen_id {
                            if active_task.is_some() {
                                app.show_toast(
                                    "Wait for current turn to finish",
                                    ToastLevel::Warning,
                                );
                            } else {
                                app.session_sidebar = None;
                                load_selected_session(app, &id, agent).await;
                            }
                        }
                    }
                    return true;
                }
            }
            if UiState::rect_contains(app.transcript_area, mouse.column, mouse.row) {
                if let Some(&(_, item_idx)) = app
                    .collapsible_header_rows
                    .iter()
                    .find(|&&(y, _)| y == mouse.row)
                {
                    if click == MouseClick::Double {
                        app.copy_path_at(item_idx);
                        return true;
                    }
                    app.toggle_item_expanded(item_idx);
                    return true;
                }
            }
            if click == MouseClick::Double {
                if let Some((item_idx, _)) = app.transcript_item_at(mouse.column, mouse.row) {
                    if app.copy_path_at(item_idx) {
                        return true;
                    }
                }
            }
            if click == MouseClick::Single && app.open_url_at(mouse.column, mouse.row) {
                return true;
            }
            app.selection = Some(MouseSelection {
                anchor: (mouse.column, mouse.row),
                focus: (mouse.column, mouse.row),
            });
            true
        }
        MouseEventKind::Drag(_) | MouseEventKind::Up(_) => {
            if let Some(ref mut sel) = app.selection {
                sel.focus = (mouse.column, mouse.row);
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

/// After a turn finishes, ask the model for a short session title when the
/// session is still unset or prompt-derived. The call is fire-and-forget;
/// failures are silent and the fallback title stays in place.
pub(crate) fn maybe_generate_session_title(app: &mut UiState, agent: &AgentHandle) {
    if !app.title_generating {
        return;
    }
    app.title_generating = false;
    let seed = app
        .history
        .first()
        .cloned()
        .unwrap_or_else(|| app.session.title.clone());
    let prompt = build_session_title_prompt(&seed);
    let agent_clone = agent.clone();
    let session_id = app.session.id.clone();
    let (title_tx, title_rx) = tokio::sync::oneshot::channel();
    app.title_rx = Some(title_rx);
    tokio::spawn(async move {
        let Some(raw) = agent_clone.side_channel_completion(prompt).await else {
            return;
        };
        let _ = title_tx.send((session_id, raw));
    });
}
