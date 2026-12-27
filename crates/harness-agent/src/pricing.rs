#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Token price table and session cost estimates.
//!
//! Prices are USD per one million tokens. Models without a known price are
//! counted but not priced; unknown models fall back to a generic estimate.
//!
//! Fallback price table. `Provider::list_models` / server metadata wins
//! when a provider reports prices; this table only covers models that
//! report none. Refresh by re-checking provider pricing pages.

#[derive(Debug, Clone, Copy)]
pub struct PricePerMillion {
    pub input: f64,
    pub output: f64,
    /// Price per million cached prompt tokens, when the provider publishes
    /// one. `None` falls back to `input` (local models and providers that
    /// do not report cache reads separately).
    pub cached_input: Option<f64>,
}

const TABLE: &[(&str, PricePerMillion)] = &[
    (
        "gpt-4o",
        PricePerMillion {
            input: 2.50,
            output: 10.00,
            cached_input: Some(1.25),
        },
    ),
    (
        "gpt-4o-mini",
        PricePerMillion {
            input: 0.15,
            output: 0.60,
            cached_input: Some(0.075),
        },
    ),
    (
        "gpt-4.1",
        PricePerMillion {
            input: 2.00,
            output: 8.00,
            cached_input: Some(0.50),
        },
    ),
    (
        "gpt-4.1-mini",
        PricePerMillion {
            input: 0.40,
            output: 1.60,
            cached_input: Some(0.10),
        },
    ),
    (
        "gpt-4.1-nano",
        PricePerMillion {
            input: 0.10,
            output: 0.40,
            cached_input: Some(0.025),
        },
    ),
    (
        "o3",
        PricePerMillion {
            input: 2.00,
            output: 8.00,
            cached_input: None,
        },
    ),
    (
        "o4-mini",
        PricePerMillion {
            input: 1.10,
            output: 4.40,
            cached_input: None,
        },
    ),
    (
        "gpt-5",
        PricePerMillion {
            input: 1.25,
            output: 10.00,
            cached_input: Some(0.125),
        },
    ),
    (
        "gpt-5-mini",
        PricePerMillion {
            input: 0.25,
            output: 2.00,
            cached_input: Some(0.025),
        },
    ),
    (
        "gpt-5-nano",
        PricePerMillion {
            input: 0.05,
            output: 0.40,
            cached_input: Some(0.005),
        },
    ),
    (
        "claude-3-5-sonnet",
        PricePerMillion {
            input: 3.00,
            output: 15.00,
            cached_input: Some(0.3),
        },
    ),
    (
        "claude-3-5-haiku",
        PricePerMillion {
            input: 0.80,
            output: 4.00,
            cached_input: Some(0.08),
        },
    ),
    (
        "claude-3-opus",
        PricePerMillion {
            input: 15.00,
            output: 75.00,
            cached_input: Some(1.5),
        },
    ),
    (
        "claude-sonnet-4",
        PricePerMillion {
            input: 3.00,
            output: 15.00,
            cached_input: Some(0.3),
        },
    ),
    (
        "claude-opus-4",
        PricePerMillion {
            input: 15.00,
            output: 75.00,
            cached_input: Some(1.5),
        },
    ),
    (
        "deepseek-chat",
        PricePerMillion {
            input: 0.27,
            output: 1.10,
            cached_input: None,
        },
    ),
    (
        "qwen",
        PricePerMillion {
            input: 0.40,
            output: 1.20,
            cached_input: None,
        },
    ),
];

fn base_model(model: &str) -> String {
    let mut slug = model.trim().to_ascii_lowercase();
    if let Some((_, rest)) = slug.rsplit_once('/') {
        slug = rest.to_string();
    }
    if let Some((rest, _)) = slug.split_once('@') {
        slug = rest.to_string();
    }
    slug
}

fn lookup(model: &str) -> Option<PricePerMillion> {
    let base = base_model(model);
    TABLE
        .iter()
        .find(|(name, _)| base == *name)
        .map(|(_, price)| *price)
}

/// Estimated USD cost for one usage record. Returns `None` when the model has
/// no known price. Cached prompt tokens bill at `cached_input` (falling back
/// to `input` when the provider publishes no cache price); the rest bill at
/// `input`. Cache writes are not reported separately by OpenAI-compatible
/// usage, so they bill at `input` as well.
pub fn estimate_cost(model: &str, usage: &crate::llm::Usage) -> Option<f64> {
    let price = lookup(model)?;
    let cached = usage.cached_tokens().min(usage.prompt_tokens);
    let uncached = usage.prompt_tokens - cached;
    let cached_price = price.cached_input.unwrap_or(price.input);
    let cost = (uncached as f64 / 1_000_000.0) * price.input
        + (cached as f64 / 1_000_000.0) * cached_price
        + (usage.completion_tokens as f64 / 1_000_000.0) * price.output;
    Some(cost)
}

/// Formatted cost like `$0.12`, `$1.23`, or `$12.34`.
pub fn format_cost(cost: f64) -> String {
    if cost < 0.005 {
        format!("${cost:.4}")
    } else {
        format!("${cost:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_model_is_priced() {
        let usage = crate::llm::Usage {
            prompt_tokens: 1_000_000,
            completion_tokens: 1_000_000,
            total_tokens: 2_000_000,
            ..Default::default()
        };
        let cost = estimate_cost("gpt-4o", &usage);
        assert!((cost.unwrap() - 12.50).abs() < 1e-9);
    }

    #[test]
    fn unknown_model_is_not_priced() {
        let usage = crate::llm::Usage {
            prompt_tokens: 1000,
            completion_tokens: 1000,
            ..Default::default()
        };
        assert!(estimate_cost("my-local-model", &usage).is_none());
    }

    #[test]
    fn cached_prompt_tokens_bill_at_cached_input_price() {
        let usage = crate::llm::Usage {
            prompt_tokens: 1_000_000,
            completion_tokens: 0,
            total_tokens: 1_000_000,
            prompt_tokens_details: Some(crate::llm::PromptTokensDetails {
                cached_tokens: 1_000_000,
            }),
            ..Default::default()
        };
        // gpt-4o cached input is 0.5x of input (2.50 -> 1.25).
        assert!((estimate_cost("gpt-4o", &usage).unwrap() - 1.25).abs() < 1e-9);
        // Claude cache reads bill at 0.1x input (3.00 -> 0.30).
        assert!((estimate_cost("claude-sonnet-4", &usage).unwrap() - 0.30).abs() < 1e-9);
        // Mixed: half cached, half fresh.
        let usage = crate::llm::Usage {
            prompt_tokens: 1_000_000,
            completion_tokens: 0,
            total_tokens: 1_000_000,
            prompt_tokens_details: Some(crate::llm::PromptTokensDetails {
                cached_tokens: 500_000,
            }),
            ..Default::default()
        };
        assert!((estimate_cost("gpt-4o", &usage).unwrap() - 1.875).abs() < 1e-9);
    }

    #[test]
    fn cached_tokens_without_cache_price_fall_back_to_input() {
        let usage = crate::llm::Usage {
            prompt_tokens: 1_000_000,
            completion_tokens: 0,
            total_tokens: 1_000_000,
            prompt_tokens_details: Some(crate::llm::PromptTokensDetails {
                cached_tokens: 1_000_000,
            }),
            ..Default::default()
        };
        // deepseek-chat publishes no cached price: cache hit bills at input.
        assert!((estimate_cost("deepseek-chat", &usage).unwrap() - 0.27).abs() < 1e-9);
    }

    #[test]
    fn base_model_strips_provider_prefix_and_version_suffix() {
        assert_eq!(base_model("openai/gpt-4o"), "gpt-4o");
        assert_eq!(base_model("gpt-4o@team"), "gpt-4o");
        assert_eq!(base_model("  GPT-4o  "), "gpt-4o");
    }

    #[test]
    fn cost_formatting_is_compact() {
        assert_eq!(format_cost(0.001), "$0.0010");
        assert_eq!(format_cost(0.123), "$0.12");
        assert_eq!(format_cost(12.345), "$12.35");
    }
}
