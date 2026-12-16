#![allow(clippy::unwrap_used, clippy::expect_used)]

use proptest::prelude::*;

use super::{sanitize_terminal_output, truncate_output};

fn utf8_text() -> impl Strategy<Value = String> {
    "\\P{C}+".prop_map(|s: String| s)
}

fn ascii_with_escapes() -> impl Strategy<Value = String> {
    "[\u{0}..]{1,200}".prop_map(|s: String| s)
}

fn mixed_text() -> impl Strategy<Value = String> {
    prop_oneof![
        utf8_text(),
        "[a-zA-Z0-9 \n]{0,100}".prop_map(|s: String| s),
        "\\x1b\\[31m[a-z]{0,10}\\x1b\\[0m".prop_map(|s: String| s),
    ]
}

fn max_bytes() -> impl Strategy<Value = usize> {
    0usize..4096
}

proptest! {
    #[test]
    fn truncate_never_panics(text in "\\PC*.{0,300}", max in max_bytes()) {
        let out = truncate_output(&text, max);
        prop_assert!(out.len() <= max.saturating_add(256));
    }

    #[test]
    fn truncate_preserves_short_text(text in "\\PC*.{0,300}", max in 64usize..4096) {
        prop_assume!(text.len() <= max);
        let out = truncate_output(&text, max);
        prop_assert_eq!(out, text);
    }

    #[test]
    fn truncate_result_is_valid_utf8(text in "\\PC*.{0,300}", max in max_bytes()) {
        let out = truncate_output(&text, max);
        prop_assert!(std::str::from_utf8(out.as_bytes()).is_ok());
    }

    #[test]
    fn truncate_keeps_head_and_tail(text in "\\PC*.{128,600}", max in 64usize..128) {
        prop_assume!(text.len() > max);
        let out = truncate_output(&text, max);
        prop_assert!(out.contains("truncated"));
    }

    #[test]
    fn sanitize_never_panics(text in "\\PC*.{0,300}") {
        let out = sanitize_terminal_output(&text);
        prop_assert!(std::str::from_utf8(out.as_bytes()).is_ok());
    }

    #[test]
    fn sanitize_strips_escape_sequences(text in mixed_text()) {
        let out = sanitize_terminal_output(&text);
        prop_assert!(!out.contains('\x1b'));
    }

    #[test]
    fn sanitize_idempotent(text in mixed_text()) {
        let once = sanitize_terminal_output(&text).into_owned();
        let twice = sanitize_terminal_output(&once).into_owned();
        prop_assert_eq!(once, twice);
    }

    #[test]
    fn sanitize_no_carriage_returns(text in ascii_with_escapes()) {
        let out = sanitize_terminal_output(&text);
        prop_assert!(!out.contains('\r'));
    }
}
