pub(crate) fn strip_transcript_gutter(line: &str) -> &str {
    if let Some(rest) = line.strip_prefix("  │ ") {
        rest
    } else if let Some(rest) = line.strip_prefix("│ ") {
        rest
    } else {
        line
    }
}
