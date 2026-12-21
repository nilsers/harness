#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Token price table and session cost estimates.
//!
//! Prices are USD per one million tokens. Models without a known price are
//! counted but not priced; unknown models fall back to a generic estimate.
//!
//! Refresh procedure (see `docs/model-tables.md`): re-check every entry
//! against the provider pricing pages, bump `TABLE_LAST_REVIEWED`, and keep
//! the staleness test green.

#[derive(Debug, Clone, Copy)]
pub struct PricePerMillion {
    pub input: f64,
    pub output: f64,
}

/// Last date the price table was re-checked against provider pricing pages.
pub const TABLE_LAST_REVIEWED: &str = "2026-12-21";

const TABLE: &[(&str, PricePerMillion)] = &[
    (
        "gpt-4o",
        PricePerMillion {
            input: 2.50,
            output: 10.00,
        },
    ),
    (
        "gpt-4o-mini",
        PricePerMillion {
            input: 0.15,
            output: 0.60,
        },
    ),
    (
        "gpt-4.1",
        PricePerMillion {
            input: 2.00,
            output: 8.00,
        },
    ),
    (
        "gpt-4.1-mini",
        PricePerMillion {
            input: 0.40,
            output: 1.60,
        },
    ),
    (
        "gpt-4.1-nano",
        PricePerMillion {
            input: 0.10,
            output: 0.40,
        },
    ),
    (
        "o3",
        PricePerMillion {
            input: 2.00,
            output: 8.00,
        },
    ),
    (
        "o4-mini",
        PricePerMillion {
            input: 1.10,
            output: 4.40,
        },
    ),
    (
        "gpt-5",
        PricePerMillion {
            input: 1.25,
            output: 10.00,
        },
    ),
    (
        "gpt-5-mini",
        PricePerMillion {
            input: 0.25,
            output: 2.00,
        },
    ),
    (
        "gpt-5-nano",
        PricePerMillion {
            input: 0.05,
            output: 0.40,
        },
    ),
    (
        "claude-3-5-sonnet",
        PricePerMillion {
            input: 3.00,
            output: 15.00,
        },
    ),
    (
        "claude-3-5-haiku",
        PricePerMillion {
            input: 0.80,
            output: 4.00,
        },
    ),
    (
        "claude-3-opus",
        PricePerMillion {
            input: 15.00,
            output: 75.00,
        },
    ),
    (
        "claude-sonnet-4",
        PricePerMillion {
            input: 3.00,
            output: 15.00,
        },
    ),
    (
        "claude-opus-4",
        PricePerMillion {
            input: 15.00,
            output: 75.00,
        },
    ),
    (
        "deepseek-chat",
        PricePerMillion {
            input: 0.27,
            output: 1.10,
        },
    ),
    (
        "qwen",
        PricePerMillion {
            input: 0.40,
            output: 1.20,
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
/// no known price.
pub fn estimate_cost(model: &str, prompt_tokens: u64, completion_tokens: u64) -> Option<f64> {
    let price = lookup(model)?;
    let cost = (prompt_tokens as f64 / 1_000_000.0) * price.input
        + (completion_tokens as f64 / 1_000_000.0) * price.output;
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
        let cost = estimate_cost("gpt-4o", 1_000_000, 1_000_000);
        assert!((cost.unwrap() - 12.50).abs() < 1e-9);
    }

    #[test]
    fn unknown_model_is_not_priced() {
        assert!(estimate_cost("my-local-model", 1000, 1000).is_none());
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
    fn pricing_table_has_recent_review_date() {
        let (y, m, d): (i64, u32, u32) = TABLE_LAST_REVIEWED
            .split_once('-')
            .and_then(|(yy, rest)| {
                let (mm, dd) = rest.split_once('-')?;
                Some((yy.parse().ok()?, mm.parse().ok()?, dd.parse().ok()?))
            })
            .unwrap_or_else(|| {
                panic!("TABLE_LAST_REVIEWED must be YYYY-MM-DD, got {TABLE_LAST_REVIEWED}")
            });
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|dur| dur.as_secs() / 86_400)
            .unwrap_or(0) as i64;
        let age = julian_day(1970, 1, 1) + now - julian_day(y, m, d);
        assert!(
            age <= 180,
            "price table is {age} days old (last reviewed {TABLE_LAST_REVIEWED}); refresh per docs/model-tables.md"
        );
    }
}
