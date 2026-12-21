use std::fmt;

/// Last date the model context-window table was re-checked against provider
/// documentation. See `docs/model-tables.md` for the refresh procedure.
pub const CONTEXT_TABLE_LAST_REVIEWED: &str = "2026-12-21";

pub const DEFAULT_CLOUD_CONTEXT_WINDOW: u64 = 128_000;
pub const DEFAULT_MLX_CONTEXT_WINDOW: u64 = 32_768;
pub const MIN_CONTEXT_WINDOW: u64 = 1_024;
pub const MAX_PLAUSIBLE_CONTEXT_WINDOW: u64 = 10_000_000;

pub const DEFAULT_MAX_OUTPUT_BYTES_CAP: usize = 32_768;
pub const MIN_DERIVED_MAX_OUTPUT_BYTES: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextWindowSource {
    ExplicitFlag,
    UserPref,
    ServerMetadata,
    ModelTable,
    RuntimeLearned,
    Fallback,
}

impl ContextWindowSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::ExplicitFlag => "cli flag",
            Self::UserPref => "saved pref",
            Self::ServerMetadata => "server /models",
            Self::ModelTable => "model table",
            Self::RuntimeLearned => "learned from server",
            Self::Fallback => "default fallback",
        }
    }
}

impl fmt::Display for ContextWindowSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelBudgets {
    pub context_window: u64,
    pub source: ContextWindowSource,
    pub compact_tokens: u64,
    pub max_output_bytes: usize,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BudgetInputs<'a> {
    pub model: &'a str,
    pub is_mlx: bool,
    pub explicit_context_window: Option<u64>,
    pub pref_context_window: Option<u64>,
    pub server_context_window: Option<u64>,
    pub learned_context_window: Option<u64>,
    pub explicit_compact_tokens: Option<u64>,
    pub explicit_max_output_bytes: Option<usize>,
    pub model_compact_overrides: &'a [(String, u64)],
}

pub fn resolve_model_budgets(inputs: BudgetInputs<'_>) -> ModelBudgets {
    let (mut context_window, mut source) = if let Some(w) = inputs
        .explicit_context_window
        .filter(|&w| w >= MIN_CONTEXT_WINDOW)
    {
        (w, ContextWindowSource::ExplicitFlag)
    } else if let Some(w) = inputs
        .pref_context_window
        .filter(|&w| w >= MIN_CONTEXT_WINDOW)
    {
        (w, ContextWindowSource::UserPref)
    } else if let Some(w) = inputs
        .server_context_window
        .filter(|&w| (MIN_CONTEXT_WINDOW..=MAX_PLAUSIBLE_CONTEXT_WINDOW).contains(&w))
    {
        (w, ContextWindowSource::ServerMetadata)
    } else if let Some(w) = lookup_known_context_window(inputs.model) {
        (w, ContextWindowSource::ModelTable)
    } else {
        let fallback = if inputs.is_mlx {
            DEFAULT_MLX_CONTEXT_WINDOW
        } else {
            DEFAULT_CLOUD_CONTEXT_WINDOW
        };
        (fallback, ContextWindowSource::Fallback)
    };

    if let Some(learned) = inputs
        .learned_context_window
        .filter(|&w| w >= MIN_CONTEXT_WINDOW)
    {
        if learned < context_window {
            context_window = learned;
            source = ContextWindowSource::RuntimeLearned;
        }
    }

    let derived = derive_compact_tokens(context_window);
    let requested = inputs
        .model_compact_overrides
        .iter()
        .find(|(model, _)| model.trim() == inputs.model.trim())
        .map(|(_, tokens)| *tokens)
        .or(inputs.explicit_compact_tokens);
    let compact_tokens = match requested {
        Some(0) => 0,
        Some(explicit) => {
            if source == ContextWindowSource::RuntimeLearned {
                explicit.min(derived)
            } else {
                explicit
            }
        }
        None => derived,
    };

    let max_output_bytes = inputs
        .explicit_max_output_bytes
        .unwrap_or_else(|| derive_max_output_bytes(context_window));

    ModelBudgets {
        context_window,
        source,
        compact_tokens,
        max_output_bytes,
    }
}

pub fn resolve_default_budgets(model: &str, is_mlx: bool) -> ModelBudgets {
    resolve_model_budgets(BudgetInputs {
        model,
        is_mlx,
        ..BudgetInputs::default()
    })
}

/// Default proactive compaction threshold: 80% of the context window,
/// leaving 20% headroom for completions, tool schemas, and summarization.
pub fn derive_compact_tokens(context_window: u64) -> u64 {
    let clamped = context_window.max(MIN_CONTEXT_WINDOW);
    (clamped.saturating_mul(4)) / 5
}

/// Scale per-stream tool output cap to ~15% of the context window (~4 bytes/tok),
/// clamped between 4 KiB and 32 KiB so small models aren't overwhelmed by one tool call.
pub fn derive_max_output_bytes(context_window: u64) -> usize {
    let approx_window_bytes = context_window.saturating_mul(4);
    let fifteen_pct = (approx_window_bytes.saturating_mul(15)) / 100;
    fifteen_pct.clamp(
        MIN_DERIVED_MAX_OUTPUT_BYTES as u64,
        DEFAULT_MAX_OUTPUT_BYTES_CAP as u64,
    ) as usize
}

/// Target token ceiling for input passed to the compaction summarizer on retry
/// or when down-switching from a much larger context model.
pub fn summary_input_target_tokens(context_window: u64) -> u64 {
    (context_window.max(MIN_CONTEXT_WINDOW).saturating_mul(60)) / 100
}

/// Target token ceiling after emergency fallback trimming.
pub fn fallback_trim_target_tokens(context_window: u64) -> u64 {
    (context_window.max(MIN_CONTEXT_WINDOW).saturating_mul(35)) / 100
}

/// Max bytes kept per tool output when shrinking messages for summarization.
pub fn shrink_tool_max_bytes(context_window: u64) -> usize {
    let scaled = (context_window.saturating_mul(4)) / 64;
    scaled.clamp(512, 8_000) as usize
}

/// Max bytes kept per message during emergency fallback trimming.
pub fn fallback_msg_max_bytes(context_window: u64) -> usize {
    let scaled = (context_window.saturating_mul(4)) / 32;
    scaled.clamp(1_024, 16_000) as usize
}

/// Look up a well-known model's context window by normalized name or explicit suffix tag.
pub fn lookup_known_context_window(raw_model: &str) -> Option<u64> {
    let trimmed = raw_model.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    // Strip Ollama-style `:tag` when matching family prefixes, while still checking full string for explicit context tags.
    let family = base.split(':').next().unwrap_or(base);

    if let Some(explicit_tag) = parse_explicit_size_tag(base) {
        return Some(explicit_tag);
    }

    // OpenAI families
    if family.starts_with("gpt-4.1") {
        return Some(1_047_576);
    }
    if family.starts_with("gpt-5") {
        return Some(400_000);
    }
    if family.starts_with("o1")
        || family.starts_with("o3")
        || family.starts_with("o4")
        || family.starts_with("codex-mini")
    {
        return Some(200_000);
    }
    if family.starts_with("gpt-4o")
        || family.starts_with("chatgpt-4o")
        || family.starts_with("gpt-4-turbo")
        || family.starts_with("gpt-4-1106")
        || family.starts_with("gpt-4-0125")
    {
        return Some(128_000);
    }
    if family.starts_with("gpt-4-32k") {
        return Some(32_768);
    }
    if family == "gpt-4" || family.starts_with("gpt-4-0613") || family.starts_with("gpt-4-0314") {
        return Some(8_192);
    }
    if family.starts_with("gpt-3.5-turbo") {
        return Some(16_385);
    }

    // Anthropic Claude families (via OpenAI-compatible proxies / OpenRouter / LiteLLM)
    if family.starts_with("claude-") {
        return Some(200_000);
    }

    // Google Gemini families
    if family.starts_with("gemini-1.5")
        || family.starts_with("gemini-2")
        || family.starts_with("gemini-3")
        || family.starts_with("gemini-4")
        || family.starts_with("gemini-exp")
        || family.starts_with("gemini-pro-1.5")
    {
        return Some(1_048_576);
    }

    // Qwen families
    if family.starts_with("qwen3-coder") {
        return Some(262_144);
    }
    if family.starts_with("qwen3") || family.starts_with("qwen2.5") || family.starts_with("qwq") {
        return Some(131_072);
    }
    if family.starts_with("qwen2") {
        return Some(32_768);
    }

    // DeepSeek families
    if family.starts_with("deepseek-coder-v2")
        || family.starts_with("deepseek-v3")
        || family.starts_with("deepseek-r1")
        || family.starts_with("deepseek-chat")
        || family.starts_with("deepseek-reasoner")
    {
        return Some(128_000);
    }
    if family.starts_with("deepseek-coder") {
        return Some(16_384);
    }

    // Meta Llama families
    if family.starts_with("llama-4") || family.starts_with("llama4") {
        return Some(1_048_576);
    }
    if family.starts_with("llama-3.1")
        || family.starts_with("llama-3.2")
        || family.starts_with("llama-3.3")
        || family.starts_with("llama3.1")
        || family.starts_with("llama3.2")
        || family.starts_with("llama3.3")
    {
        return Some(131_072);
    }
    if family.starts_with("llama-3") || family.starts_with("llama3") {
        return Some(8_192);
    }
    if family.starts_with("codellama") {
        return Some(16_384);
    }
    if family.starts_with("llama-2") || family.starts_with("llama2") {
        return Some(4_096);
    }

    // Mistral families
    if family.starts_with("codestral")
        || family.starts_with("devstral")
        || family.starts_with("mistral-large")
        || family.starts_with("mistral-medium")
        || family.starts_with("mistral-small")
        || family.starts_with("ministral")
        || family.starts_with("pixtral")
    {
        return Some(128_000);
    }
    if family.starts_with("mixtral-8x22b") {
        return Some(65_536);
    }
    if family.starts_with("mistral-7b") || family.starts_with("mixtral-8x7b") {
        return Some(32_768);
    }

    // Gemma / Phi / GLM / Kimi / Grok
    if family.starts_with("gemma-3") || family.starts_with("gemma3") {
        return Some(131_072);
    }
    if family.starts_with("gemma-2") || family.starts_with("gemma2") {
        return Some(8_192);
    }
    if family.starts_with("phi-4") || family.starts_with("phi4") {
        return Some(16_384);
    }
    if family.starts_with("glm-4") || family.starts_with("glm-5") {
        return Some(128_000);
    }
    if family.starts_with("kimi-k2.5") {
        return Some(262_144);
    }
    if family.starts_with("kimi-k2") {
        return Some(131_072);
    }
    if family.starts_with("grok-2") || family.starts_with("grok-3") || family.starts_with("grok-4")
    {
        return Some(131_072);
    }

    None
}

/// Detect explicit context-window suffixes in model IDs such as
/// `moonshot-v1-128k`, `qwen2.5-14b-instruct-1m`, or `qwen2.5-coder:32k`.
fn parse_explicit_size_tag(base_lower: &str) -> Option<u64> {
    for token in base_lower.split(['-', '_', ':', '.']) {
        if token == "1m" {
            return Some(1_048_576);
        }
        if token == "2m" {
            return Some(2_097_152);
        }
        if let Some(num_str) = token.strip_suffix('k') {
            if let Ok(k) = num_str.parse::<u64>() {
                // Only match standard context window tags, never mixture-of-experts or param tags.
                let tokens = match k {
                    4 => Some(4_096),
                    8 => Some(8_192),
                    16 => Some(16_384),
                    24 => Some(24_576),
                    32 => Some(32_768),
                    48 => Some(49_152),
                    64 => Some(65_536),
                    100 => Some(100_000),
                    128 => Some(128_000),
                    200 => Some(200_000),
                    256 => Some(262_144),
                    512 => Some(524_288),
                    1000 | 1024 => Some(1_048_576),
                    _ => None,
                };
                if tokens.is_some() {
                    return tokens;
                }
            }
        }
    }
    None
}

/// Parse an exact server-enforced context window from a provider HTTP 400 error message.
///
/// Recognizes formats across OpenAI, vLLM, oMLX/MLX, llama.cpp, SGLang, Anthropic/LiteLLM:
/// - `"maximum context length is 32768 tokens"`
/// - `"max_model_len (16384 tokens)"` / `"max_model_len=8192"` / `"max_model_len is 16384"`
/// - `"exceeds the available context size (8192 tokens)"`
/// - `"prompt is too long: 210450 tokens > 200000 maximum"`
/// - `"n_ctx = 4096"` / `"context_length: 32768"`
pub fn parse_context_limit_from_error(err_text: &str) -> Option<u64> {
    let lower = err_text.to_ascii_lowercase();

    // Pattern 1: "<used> tokens > <limit>" (Anthropic / LiteLLM / proxies)
    if let Some(gt_idx) = lower.find("tokens >") {
        if let Some(limit) = first_number_after(&lower[gt_idx + "tokens >".len()..]) {
            if is_plausible_limit(limit) {
                return Some(limit);
            }
        }
    }

    // Pattern 2: well-known key/phrase prefixes followed closely by the limit number.
    const PREFIXES: &[&str] = &[
        "maximum context length is",
        "maximum context length of",
        "maximum context length:",
        "max context length is",
        "max context length:",
        "available context size",
        "exceeds the context window of",
        "context window of",
        "context window is",
        "context length of",
        "context_length=",
        "context_length:",
        "max_model_len=",
        "max_model_len:",
        "max_model_len is",
        "max_model_len",
        "maximum prompt length is",
        "n_ctx =",
        "n_ctx=",
        "n_ctx:",
    ];

    for prefix in PREFIXES {
        if let Some(idx) = lower.find(prefix) {
            let tail = &lower[idx + prefix.len()..];
            // Only inspect the immediate neighborhood (next 32 bytes) so we don't grab an unrelated number later in the sentence.
            let window_end = floor_ascii_slice(tail, 32);
            if let Some(limit) = first_number_after(&tail[..window_end]) {
                if is_plausible_limit(limit) {
                    return Some(limit);
                }
            }
        }
    }

    None
}

fn floor_ascii_slice(s: &str, max_len: usize) -> usize {
    crate::tool::floor_char_boundary(s, max_len)
}

fn first_number_after(s: &str) -> Option<u64> {
    let mut started = false;
    let mut digits = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            started = true;
            digits.push(ch);
        } else if started && ch == ',' {
            // Handle comma-formatted numbers like "128,000"
            continue;
        } else if started {
            break;
        }
    }
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok()
    }
}

fn is_plausible_limit(n: u64) -> bool {
    (MIN_CONTEXT_WINDOW..=MAX_PLAUSIBLE_CONTEXT_WINDOW).contains(&n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_compact_overrides_take_precedence_over_global_flag() {
        let overrides = vec![("gpt-4o".to_string(), 50_000u64)];
        let budgets = resolve_model_budgets(BudgetInputs {
            model: "gpt-4o",
            explicit_compact_tokens: Some(90_000),
            model_compact_overrides: &overrides,
            ..BudgetInputs::default()
        });
        assert_eq!(budgets.compact_tokens, 50_000);

        let budgets = resolve_model_budgets(BudgetInputs {
            model: "claude-sonnet-4",
            explicit_compact_tokens: Some(90_000),
            model_compact_overrides: &overrides,
            ..BudgetInputs::default()
        });
        assert_eq!(budgets.compact_tokens, 90_000);

        let budgets = resolve_model_budgets(BudgetInputs {
            model: "gpt-4o",
            model_compact_overrides: &overrides,
            ..BudgetInputs::default()
        });
        assert_eq!(budgets.compact_tokens, 50_000);
    }

    #[test]
    fn zero_override_disables_token_trigger() {
        let overrides = vec![("qwen3-coder".to_string(), 0u64)];
        let budgets = resolve_model_budgets(BudgetInputs {
            model: "qwen3-coder",
            model_compact_overrides: &overrides,
            ..BudgetInputs::default()
        });
        assert_eq!(budgets.compact_tokens, 0);
    }

    #[test]
    fn override_is_capped_for_runtime_learned_windows() {
        let overrides = vec![("small-model".to_string(), 100_000u64)];
        let budgets = resolve_model_budgets(BudgetInputs {
            model: "small-model",
            learned_context_window: Some(8_192),
            model_compact_overrides: &overrides,
            ..BudgetInputs::default()
        });
        assert_eq!(budgets.compact_tokens, derive_compact_tokens(8_192));
    }

    #[test]
    fn resolves_known_model_families_and_explicit_tags() {
        assert_eq!(lookup_known_context_window("gpt-4o"), Some(128_000));
        assert_eq!(
            lookup_known_context_window("gpt-4o-mini-2024-07-18"),
            Some(128_000)
        );
        assert_eq!(lookup_known_context_window("gpt-4.1-mini"), Some(1_047_576));
        assert_eq!(lookup_known_context_window("o3-mini"), Some(200_000));
        assert_eq!(
            lookup_known_context_window("anthropic/claude-sonnet-4-20250514"),
            Some(200_000)
        );
        assert_eq!(
            lookup_known_context_window("gemini-2.5-pro"),
            Some(1_048_576)
        );
        assert_eq!(
            lookup_known_context_window("mlx-community/Qwen2.5-Coder-32B-Instruct-4bit"),
            Some(131_072)
        );
        assert_eq!(
            lookup_known_context_window("qwen2.5-14b-instruct-1m"),
            Some(1_048_576)
        );
        assert_eq!(lookup_known_context_window("moonshot-v1-32k"), Some(32_768));
        assert_eq!(
            lookup_known_context_window("qwen2.5-coder:16k"),
            Some(16_384)
        );
        assert_eq!(
            lookup_known_context_window("llama-3-8b-instruct"),
            Some(8_192)
        );
        assert_eq!(
            lookup_known_context_window("custom-local-finetune-7b"),
            None
        );
    }

    #[test]
    fn priority_order_and_proportional_scaling_work() {
        // Fallback: MLX vs Cloud
        let mlx_unknown = resolve_default_budgets("my-local-model", true);
        assert_eq!(mlx_unknown.context_window, 32_768);
        assert_eq!(mlx_unknown.source, ContextWindowSource::Fallback);
        assert_eq!(mlx_unknown.compact_tokens, 26_214);
        assert_eq!(mlx_unknown.max_output_bytes, 19_660);

        let cloud_unknown = resolve_default_budgets("my-cloud-model", false);
        assert_eq!(cloud_unknown.context_window, 128_000);
        assert_eq!(cloud_unknown.source, ContextWindowSource::Fallback);
        assert_eq!(cloud_unknown.compact_tokens, 102_400);
        assert_eq!(cloud_unknown.max_output_bytes, 32_768);

        // Small 8k model clamps tool output to ~4.9 KiB
        let small = resolve_default_budgets("llama-3-8b", true);
        assert_eq!(small.context_window, 8_192);
        assert_eq!(small.compact_tokens, 6_553);
        assert_eq!(small.max_output_bytes, 4_915);

        // Server /models overrides built-in table (e.g. Qwen2.5 loaded with 16k KV cache in vLLM/oMLX)
        let server_capped = resolve_model_budgets(BudgetInputs {
            model: "mlx-community/Qwen2.5-Coder-32B-Instruct-4bit",
            is_mlx: true,
            server_context_window: Some(16_384),
            ..BudgetInputs::default()
        });
        assert_eq!(server_capped.context_window, 16_384);
        assert_eq!(server_capped.source, ContextWindowSource::ServerMetadata);
        assert_eq!(server_capped.compact_tokens, 13_107);
        assert_eq!(server_capped.max_output_bytes, 9_830);

        // User pref overrides server metadata, and CLI flag overrides user pref
        let pref = resolve_model_budgets(BudgetInputs {
            model: "gpt-4o",
            pref_context_window: Some(65_536),
            server_context_window: Some(128_000),
            ..BudgetInputs::default()
        });
        assert_eq!(pref.context_window, 65_536);
        assert_eq!(pref.source, ContextWindowSource::UserPref);

        let flag = resolve_model_budgets(BudgetInputs {
            model: "gpt-4o",
            explicit_context_window: Some(49_152),
            pref_context_window: Some(65_536),
            ..BudgetInputs::default()
        });
        assert_eq!(flag.context_window, 49_152);
        assert_eq!(flag.source, ContextWindowSource::ExplicitFlag);

        // Runtime learned ceiling clamps overly optimistic assumptions
        let learned = resolve_model_budgets(BudgetInputs {
            model: "qwen3-32b",
            is_mlx: true,
            learned_context_window: Some(24_576),
            ..BudgetInputs::default()
        });
        assert_eq!(learned.context_window, 24_576);
        assert_eq!(learned.source, ContextWindowSource::RuntimeLearned);
        assert_eq!(learned.compact_tokens, 19_660);
    }

    #[test]
    fn parses_context_limits_from_provider_errors() {
        assert_eq!(
            parse_context_limit_from_error(
                "API error (400): This model's maximum context length is 32768 tokens. However, your messages resulted in 35120 tokens."
            ),
            Some(32_768)
        );
        assert_eq!(
            parse_context_limit_from_error(
                "BadRequestError: 'max_model_len' (16384 tokens) exceeded by prompt (18000 tokens)"
            ),
            Some(16_384)
        );
        assert_eq!(
            parse_context_limit_from_error(
                "API error (400): prompt is too long: 210450 tokens > 200000 maximum"
            ),
            Some(200_000)
        );
        assert_eq!(
            parse_context_limit_from_error(
                "request (12345 tokens) exceeds the available context size (8192 tokens), try increasing n_ctx"
            ),
            Some(8_192)
        );
        assert_eq!(
            parse_context_limit_from_error("API error (400): context_length_exceeded"),
            None
        );
    }
}

#[cfg(test)]
mod refresh_tests {
    use super::*;

    fn julian_day(y: i64, m: u32, d: u32) -> i64 {
        let a = (14 - m as i64) / 12;
        let y2 = y + 4800 - a;
        let m2 = m as i64 + 12 * a - 3;
        d as i64 + (153 * m2 + 2) / 5 + 365 * y2 + y2 / 4 - y2 / 100 + y2 / 400 - 32045
    }

    #[test]
    fn context_table_has_recent_review_date() {
        let (y, m, d): (i64, u32, u32) = CONTEXT_TABLE_LAST_REVIEWED
            .split_once('-')
            .and_then(|(yy, rest)| {
                let (mm, dd) = rest.split_once('-')?;
                Some((yy.parse().ok()?, mm.parse().ok()?, dd.parse().ok()?))
            })
            .unwrap_or_else(|| {
                panic!(
                    "CONTEXT_TABLE_LAST_REVIEWED must be YYYY-MM-DD, got {CONTEXT_TABLE_LAST_REVIEWED}"
                )
            });
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|dur| dur.as_secs() / 86_400)
            .unwrap_or(0) as i64;
        let age = julian_day(1970, 1, 1) + now - julian_day(y, m, d);
        assert!(
            age <= 180,
            "context table is {age} days old (last reviewed {CONTEXT_TABLE_LAST_REVIEWED}); refresh per docs/model-tables.md"
        );
    }
}
