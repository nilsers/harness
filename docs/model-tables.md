# Model Table Refresh Procedure

`src/pricing.rs` (token prices) and `src/model_limits.rs` (context windows)
are static snapshots. They drift when providers release new models or change
prices. This document is the refresh procedure.

## Cadence

Review both tables at least every 90 days, and whenever a new model family
you use is released. The staleness tests below fail when a review date is
missing or older than 180 days; they do not fetch anything from the network.

## Procedure

1. Re-check every `TABLE` entry in `src/pricing.rs` against the provider
   pricing pages (OpenAI, Anthropic, DeepSeek, Alibaba Qwen). Update the
   `PricePerMillion` values.
2. Re-check `lookup_known_context_window` family prefixes in
   `src/model_limits.rs` against provider documentation. Add new family
   prefixes for newly released models; keep the ordering (most specific
   prefix first) so `gpt-4.1` does not get shadowed by `gpt-4`.
3. Bump `TABLE_LAST_REVIEWED` in `src/pricing.rs` and
   `CONTEXT_TABLE_LAST_REVIEWED` in `src/model_limits.rs` to today's date.
4. Run `./scripts/check.sh`. The staleness tests
   (`pricing_table_has_recent_review_date`,
   `context_table_has_recent_review_date`) must pass.
5. Commit with a `chore(models): refresh price and context tables` message.

## What the tests do not do

They cannot detect a missing new model family (no network access in tests)
and cannot verify a price number. They only enforce that a human review
happened recently and that the tables stay internally consistent. The 90-day
cadence and the release-triggered review are the real protection.
