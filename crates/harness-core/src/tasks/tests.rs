use super::*;
use crate::tool::{TaskAction, TasksArgs};
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn must_ok<T, E: std::fmt::Debug>(res: std::result::Result<T, E>, ctx: &str) -> T {
    match res {
        Ok(val) => val,
        Err(err) => panic!("{ctx}: {err:?}"),
    }
}

fn temp_store(label: &str) -> (PathBuf, TaskStore) {
    let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "harness_tasks_test_{label}_{}_{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let store = TaskStore::in_dir(dir.clone());
    (dir, store)
}

fn args(action: TaskAction) -> TasksArgs {
    TasksArgs {
        action,
        steps: None,
        id: None,
        next_id: None,
        note: None,
    }
}

#[test]
fn markdown_round_trip_preserves_statuses_notes_and_parens() {
    let list = TaskList {
        items: vec![
            TaskItem {
                id: 1,
                title: "Inspect parser (edge case)".to_string(),
                status: TaskStatus::Done,
                note: None,
            },
            TaskItem {
                id: 2,
                title: "Implement UTF-8 🚀 handling".to_string(),
                status: TaskStatus::InProgress,
                note: None,
            },
            TaskItem {
                id: 3,
                title: "Add tests (unit + prop)".to_string(),
                status: TaskStatus::Pending,
                note: None,
            },
            TaskItem {
                id: 4,
                title: "Skip optional step".to_string(),
                status: TaskStatus::Skipped,
                note: Some("not needed (for now)".to_string()),
            },
            TaskItem {
                id: 5,
                title: "Run clippy".to_string(),
                status: TaskStatus::Failed,
                note: Some("warning in Foo".to_string()),
            },
        ],
        next_id: 6,
    };

    let md = list.to_markdown(Some("1734861000-1"));
    let parsed = must_ok(TaskList::from_markdown(&md), "parse round-trip");
    assert_eq!(parsed, list);
}

#[test]
fn markdown_parser_tolerates_external_edits_and_normalizes_ids() {
    let raw = "\
# Tasks

- [/] Implement bar
- [X] #0 Zero id gets reassigned
- [x] #2 Explicit id two
- [ ] #2 Duplicate id two gets reassigned
";
    let parsed = must_ok(TaskList::from_markdown(raw), "tolerant parse");
    assert_eq!(parsed.items.len(), 4);
    assert_eq!(parsed.items[0].status, TaskStatus::InProgress);
    assert_eq!(parsed.items[1].status, TaskStatus::Done);
    assert_eq!(parsed.items[2].id, 2);
    let ids: HashSet<usize> = parsed.items.iter().map(|i| i.id).collect();
    assert_eq!(ids.len(), 4);
    assert!(!ids.contains(&0));
    assert!(parsed.next_id > ids.iter().copied().max().unwrap_or(0));
}

#[test]
fn actions_validate_before_mutating() {
    let mut list = TaskList::default();
    let mut plan = args(TaskAction::Plan);
    plan.steps = Some(vec!["Step one".to_string(), "Step two\nline".to_string()]);
    assert_eq!(
        must_ok(list.apply_action(plan), "plan"),
        TaskActionOutcome::Mutated { cleared: false }
    );
    assert_eq!(list.items[1].title, "Step two line");

    let mut bad_done = args(TaskAction::Done);
    bad_done.id = Some(1);
    bad_done.next_id = Some(1);
    let before = list.clone();
    assert!(list.apply_action(bad_done).is_err());
    assert_eq!(list, before);

    let mut done_1 = args(TaskAction::Done);
    done_1.id = Some(1);
    done_1.next_id = Some(2);
    must_ok(list.apply_action(done_1), "done 1 -> 2");
    assert_eq!(list.items[0].status, TaskStatus::Done);
    assert_eq!(list.items[1].status, TaskStatus::InProgress);

    let mut done_2_to_1 = args(TaskAction::Done);
    done_2_to_1.id = Some(2);
    done_2_to_1.next_id = Some(1);
    let before_terminal = list.clone();
    assert!(list.apply_action(done_2_to_1).is_err());
    assert_eq!(list, before_terminal);

    let mut add = args(TaskAction::Add);
    add.steps = Some(vec!["Step three".to_string()]);
    must_ok(list.apply_action(add), "add step 3");
    assert_eq!(list.items[2].id, 3);
    assert_eq!(list.next_id, 4);
}

#[test]
fn format_for_context_respects_budget_and_utf8() {
    let mut list = TaskList::default();
    let mut plan = args(TaskAction::Plan);
    plan.steps = Some(
        (1..=12)
            .map(|i| format!("Step {i} — implement 🚀 feature segment {i}"))
            .collect(),
    );
    must_ok(list.apply_action(plan), "plan");
    let mut done_1 = args(TaskAction::Done);
    done_1.id = Some(1);
    done_1.next_id = Some(2);
    must_ok(list.apply_action(done_1), "done 1");

    let rendered = list.format_for_context(256);
    assert!(rendered.len() <= 256, "len was {}", rendered.len());
    assert!(rendered.contains("Completed: 1 done"));
    assert!(rendered.contains("▶ #2"));
}

#[test]
fn task_store_atomic_save_conflict_detection_and_path_safety() {
    let (dir, store) = temp_store("store");
    assert!(store.task_path("").is_err());
    assert!(store.task_path("../escape").is_err());
    assert!(store.task_path("a/b").is_err());
    assert!(store.task_path("a\\b").is_err());

    assert!(must_ok(store.load_if_exists("s1"), "load missing").is_none());

    let mut list = TaskList::default();
    let mut plan = args(TaskAction::Plan);
    plan.steps = Some(vec!["Alpha".to_string(), "Beta".to_string()]);
    must_ok(list.apply_action(plan), "plan");

    let stamp1 = must_ok(store.save_checked("s1", &list, None), "initial save");
    assert!(!dir.join("s1.md.tmp").exists());

    let loaded = must_ok(store.load_if_exists("s1"), "load saved");
    let Some(loaded) = loaded else {
        panic!("expected saved task file");
    };
    assert_eq!(loaded.list, list);
    assert_eq!(loaded.stamp, stamp1);

    // Simulate external modification after load_if_exists
    let path = must_ok(store.task_path("s1"), "path");
    let modified_md = "# Tasks (session: s1)\n\n- [x] #1 Alpha\n- [ ] #2 Gamma\n";
    must_ok(fs::write(&path, modified_md), "external edit");

    // Saving with stale stamp1 must fail instead of clobbering external edit
    let mut start_2 = args(TaskAction::Start);
    start_2.id = Some(2);
    must_ok(list.apply_action(start_2), "start 2");
    let conflict = store.save_checked("s1", &list, Some(&stamp1));
    assert!(conflict.is_err(), "expected conflict error");
    let on_disk = must_ok(fs::read_to_string(&path), "read after conflict");
    assert_eq!(on_disk, modified_md);

    // Corrupt file surfaces Err
    must_ok(fs::write(&path, "not valid task markdown"), "write corrupt");
    assert!(store.load_if_exists("s1").is_err());

    must_ok(store.delete("s1"), "delete");
    assert!(!path.exists());
    let _ = fs::remove_dir_all(&dir);
}
