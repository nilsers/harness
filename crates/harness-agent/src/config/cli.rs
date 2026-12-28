pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-4o";
pub const DEFAULT_MLX_BASE_URL: &str = "http://localhost:8000/v1";
pub const DEFAULT_OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";

pub const DEFAULT_TIMEOUT_SECS: u64 = 300;

/// Default cap on tool rounds per turn for interactive turns.
pub const DEFAULT_MAX_TURNS: usize = 1000;

/// Default cap on tool rounds per turn while a goal is active.
pub const GOAL_MAX_TURNS: usize = 1_000;

pub use harness_providers::ReasoningEffort;

/// Returns true if `url` points to a loopback/local address that typically does not require an API key.
pub fn is_local_base_url(url: &str) -> bool {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    let authority = without_scheme.split('/').next().unwrap_or("");
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1" | "0.0.0.0"
    ) || host.ends_with(".local")
}
