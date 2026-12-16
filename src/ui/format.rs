use ratatui::text::Span;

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

pub(super) fn truncate_preview(s: &str, max_width: usize) -> String {
    let trimmed = s.trim();
    let total = Span::raw(trimmed).width();
    if total <= max_width {
        return trimmed.to_string();
    }
    let mut width = 0usize;
    let mut head = String::new();
    for ch in trimmed.chars() {
        let w = Span::raw(ch.to_string()).width();
        if width + w > max_width.saturating_sub(1) {
            break;
        }
        head.push(ch);
        width += w;
    }
    format!("{head}\u{2026}")
}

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

#[cfg(test)]
pub(super) fn truncate_preview_for_test(s: &str, max_width: usize) -> String {
    truncate_preview(s, max_width)
}
