use std::collections::HashSet;

use super::{sanitize_field, TaskItem, TaskList, TaskStatus, MAX_TASK_TITLE_BYTES};
use crate::tool::{TaskAction, TasksArgs};
use ::proptest::prelude::*;

fn arb_status() -> impl Strategy<Value = TaskStatus> {
    prop_oneof![
        Just(TaskStatus::Pending),
        Just(TaskStatus::InProgress),
        Just(TaskStatus::Done),
        Just(TaskStatus::Skipped),
        Just(TaskStatus::Failed),
    ]
}

fn arb_title() -> impl Strategy<Value = String> {
    prop_oneof![
        "[A-Za-z0-9 _()./:-]{1,36}".prop_map(|s: String| s),
        "[🚀✅🔧 αβγ]{1,12}".prop_map(|s: String| s),
    ]
    .prop_filter("non-blank after trim", |s| !s.trim().is_empty())
}

fn arb_task_list() -> impl Strategy<Value = TaskList> {
    prop::collection::vec((arb_title(), arb_status()), 0..16).prop_map(|entries| {
        let items: Vec<TaskItem> = entries
            .into_iter()
            .enumerate()
            .filter_map(|(idx, (raw_title, status))| {
                let title = sanitize_field(&raw_title, MAX_TASK_TITLE_BYTES)?;
                Some(TaskItem {
                    id: idx + 1,
                    title,
                    status,
                    note: None,
                })
            })
            .collect();
        let next_id = items.iter().map(|i| i.id).max().unwrap_or(0) + 1;
        TaskList { items, next_id }
    })
}

proptest! {
    #[test]
    fn markdown_round_trip_preserves_generated_lists(list in arb_task_list()) {
        let md = list.to_markdown(Some("prop-session"));
        let parsed = match TaskList::from_markdown(&md) {
            Ok(p) => p,
            Err(err) => return Err(TestCaseError::fail(format!("round-trip failed: {err:?}"))),
        };
        prop_assert_eq!(parsed, list);
    }

    #[test]
    fn arbitrary_markdown_never_panics_and_keeps_unique_ids(input in "\\PC{0,256}") {
        if let Ok(parsed) = TaskList::from_markdown(&input) {
            let ids: HashSet<usize> = parsed.items.iter().map(|i| i.id).collect();
            prop_assert_eq!(ids.len(), parsed.items.len());
            prop_assert!(!ids.contains(&0));
            let max_id = ids.into_iter().max().unwrap_or(0);
            prop_assert!(parsed.next_id > max_id);
        }
    }

    #[test]
    fn formatting_always_respects_byte_budget(
        list in arb_task_list(),
        max_bytes in prop::sample::select(vec![0usize, 1, 3, 16, 64, 256, 1024, 2048])
    ) {
        let ctx = list.format_for_context(max_bytes);
        let listed = list.format_list(max_bytes);
        prop_assert!(ctx.len() <= max_bytes);
        prop_assert!(listed.len() <= max_bytes);
    }

    #[test]
    fn invalid_actions_preserve_task_list_unchanged(
        mut list in arb_task_list(),
        bad_id in 50usize..120
    ) {
        let before = list.clone();
        let res = list.apply_action(TasksArgs {
            action: TaskAction::Done,
            steps: None,
            id: Some(bad_id),
            next_id: None,
            note: None,
        });
        prop_assert!(res.is_err());
        prop_assert_eq!(list, before);
    }
}
