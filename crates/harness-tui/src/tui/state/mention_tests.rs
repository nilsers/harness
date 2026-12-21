#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::super::events::{handle_key_event_for_test, refresh_mention_for_test};
use super::*;
use crate::theme::Theme;
use clap::Parser;
use harness_core::agent::ExecutionMode;
use harness_core::config::Config;
use std::sync::Arc;

fn key(code: crossterm::event::KeyCode) -> crossterm::event::KeyEvent {
    crossterm::event::KeyEvent::new(code, crossterm::event::KeyModifiers::empty())
}

fn harness() -> (
    Arc<tokio::sync::Mutex<harness_core::agent::Agent<super::super::tests::MockLlmClient>>>,
    tokio::sync::mpsc::UnboundedSender<harness_core::agent::AgentEvent>,
) {
    use harness_core::agent::{Agent, ExecutionMode, SharedExecutionMode};
    let client = Arc::new(super::super::tests::MockLlmClient);
    let cfg = Config::parse_from(["harness", "--no-stream"]);
    let agent = Arc::new(tokio::sync::Mutex::new(Agent::new(
        client,
        &cfg,
        SharedExecutionMode::new(ExecutionMode::Auto),
    )));
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    (agent, tx)
}

fn temp_project() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "harness-mention-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src").join("main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(dir.join("README.md"), "# hi\n").unwrap();
    dir
}

#[test]
fn mention_state_fields_default() {
    let mut app = App::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    assert_eq!(app.mention_selected, 0);
    assert!(app.mention_cache.is_none());
    app.insert_char('@');
    assert_eq!(app.mention_selected, 0);
}

#[test]
fn candidates_include_files_and_skip_dirs() {
    let dir = temp_project();
    std::fs::create_dir_all(dir.join("target")).unwrap();
    std::fs::write(dir.join("target").join("main.rs"), "x\n").unwrap();
    let results = candidates_for(&dir, "main");
    assert!(results.iter().any(|p| p.ends_with("src/main.rs")));
    assert!(!results
        .iter()
        .any(|p| p.to_string_lossy().contains("target")));
}

#[tokio::test]
async fn tab_completes_file_path() {
    let dir = temp_project();
    let mut app = App::new(
        "m".to_string(),
        dir.to_string_lossy().to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "read @src/ma".to_string();
    app.cursor = app.input.chars().count();
    let (agent, tx) = harness();
    let mut active = None;
    handle_key_event_for_test(
        &mut app,
        key(crossterm::event::KeyCode::Tab),
        &agent,
        &tx,
        &mut active,
    )
    .await;
    assert_eq!(app.input, "read src/main.rs ");
    assert!(!app.input.contains('@'));
    assert_eq!(app.cursor, app.input.chars().count());
}

#[tokio::test]
async fn directory_completion_adds_trailing_slash() {
    let dir = temp_project();
    let mut app = App::new(
        "m".to_string(),
        dir.to_string_lossy().to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "@sr".to_string();
    app.cursor = app.input.chars().count();
    let (agent, tx) = harness();
    let mut active = None;
    handle_key_event_for_test(
        &mut app,
        key(crossterm::event::KeyCode::Enter),
        &agent,
        &tx,
        &mut active,
    )
    .await;
    assert_eq!(app.input, "src/");
}

#[test]
fn no_popup_state_for_plain_text() {
    let dir = temp_project();
    let mut app = App::new(
        "m".to_string(),
        dir.to_string_lossy().to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "hello world".to_string();
    app.cursor = app.input.chars().count();
    assert!(find_mention(&app.input, app.cursor).is_none());
}

#[test]
fn cache_invalidated_on_input_change() {
    let dir = temp_project();
    let mut app = App::new(
        "m".to_string(),
        dir.to_string_lossy().to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "@main".to_string();
    app.cursor = app.input.chars().count();
    let first = refresh_mention_for_test(&mut app);
    assert!(first.is_some());
    app.input = "@README".to_string();
    let second = refresh_mention_for_test(&mut app);
    assert!(second.unwrap().candidates[0].ends_with("README.md"));
}

#[tokio::test]
async fn typing_at_populates_mention_popup_cache() {
    let dir = temp_project();
    let mut app = App::new(
        "m".to_string(),
        dir.to_string_lossy().to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    assert!(app.mention_cache.is_none());
    let (agent, tx) = harness();
    let mut active = None;
    for c in "@m".chars() {
        handle_key_event_for_test(
            &mut app,
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(c),
                crossterm::event::KeyModifiers::empty(),
            ),
            &agent,
            &tx,
            &mut active,
        )
        .await;
    }
    let cached = app
        .mention_cache
        .as_ref()
        .expect("popup cache must be set while typing");
    assert_eq!(cached.0, "m");
    assert!(!cached.1.is_empty());
    assert!(cached
        .1
        .iter()
        .any(|p| p.file_name().unwrap() == "README.md"));
}

#[tokio::test]
async fn mention_down_tab_selects_second_candidate_and_unmatched_space_is_not_hijacked() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let dir = temp_project();
    let mut app = App::new(
        "m".to_string(),
        dir.to_string_lossy().to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let (agent, tx) = harness();
    let mut active = None;
    for c in "@m".chars() {
        handle_key_event_for_test(
            &mut app,
            KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            &agent,
            &tx,
            &mut active,
        )
        .await;
    }
    let second_name = app
        .mention_cache
        .as_ref()
        .and_then(|(_, cands)| cands.get(1))
        .and_then(|p| p.strip_prefix(&dir).ok())
        .map(|p| p.to_string_lossy().replace('\\', "/"));
    assert!(second_name.is_some());

    // Down selects candidate #1, Tab inserts candidate #1 (not #0).
    handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active,
    )
    .await;
    assert_eq!(app.mention_selected, 1);

    handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active,
    )
    .await;
    if let Some(expected) = second_name {
        assert!(
            app.input.contains(&expected),
            "expected '{}' in '{}'",
            expected,
            app.input
        );
    }

    // Unmatched @decorator + Space inserts the space instead of swallowing it.
    app.input = "@decorator".to_string();
    app.cursor = app.input.chars().count();
    app.mention_cache = None;
    handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active,
    )
    .await;
    assert_eq!(app.input, "@decorator ");

    // Esc dismisses an active mention popup.
    app.input = "@m".to_string();
    app.cursor = app.input.chars().count();
    app.mention_cache = None;
    app.mention_dismissed = false;
    let _ = refresh_mention_for_test(&mut app);
    handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active,
    )
    .await;
    assert!(app.mention_dismissed);
    assert!(app.mention_cache.is_none());
}
