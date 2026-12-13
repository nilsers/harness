/// Format a millisecond duration as a human-readable string.
pub(super) fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

/// Truncate a string to at most `max_chars` characters, adding an ellipsis.
pub(super) fn truncate_preview(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let head: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}\u{2026}")
    }
}

/// Suggest a remediation hint for common error messages.
pub(super) fn suggest_error_remediation(err: &str) -> Option<&'static str> {
    let lower = err.to_ascii_lowercase();
    if lower.contains("session") {
        Some("Check ~/.harness/sessions/ permissions and disk space")
    } else if lower.contains("401")
        || lower.contains("403")
        || lower.contains("unauthorized")
        || lower.contains("api key")
    {
        Some("Check your API key environment variable (e.g. OPENAI_API_KEY)")
    } else if lower.contains("429") || lower.contains("rate limit") {
        Some("Wait a moment and retry, or switch to a lower-rate model")
    } else if lower.contains("connection")
        || lower.contains("refused")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("dns")
    {
        Some("Verify your LLM server is running and check --base-url")
    } else if lower.contains("plan mode") {
        Some("Run /plan <task> or press Shift+Tab to enter Plan Mode")
    } else if lower.contains("unknown command") {
        Some("Type / to browse available slash commands or run /help")
    } else if lower.contains("clipboard") {
        Some("Ensure pbcopy (macOS) or wl-copy/xclip (Linux) is installed")
    } else if lower.contains("git") {
        Some("Run `git status` to inspect repository state")
    } else {
        None
    }
}
