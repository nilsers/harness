# Markdown Rendering Alignment with `render-markdown.nvim`

Checklist of mismatches and missing features found when comparing `src/markdown/` against `~/workspace/github/render-markdown.nvim`.

## Callouts (`src/markdown/callout.rs`)

- [ ] Add missing `[!HINT]` callout (`󰌶` / `✦`, title `Hint`, tone `Success`)
- [ ] Add missing `[!ATTENTION]` callout (`󰀪` / `⚠`, title `Attention`, tone `Warn`)
- [ ] Preserve individual default titles for callout aliases instead of collapsing them:
  - [ ] `[!SUMMARY]` -> `Summary`, `[!TLDR]` -> `Tldr` (currently `Abstract`)
  - [ ] `[!CHECK]` -> `Check`, `[!DONE]` -> `Done` (currently `Success`)
  - [ ] `[!HELP]` -> `Help`, `[!FAQ]` -> `Faq` (currently `Question`)
  - [ ] `[!FAIL]` -> `Fail`, `[!MISSING]` -> `Missing` (currently `Failure`)
  - [ ] `[!ERROR]` -> `Error` (currently `Danger`)
  - [ ] `[!CITE]` -> `Cite` (currently `Quote`)
- [ ] Align callout tones/highlights with `render-markdown.nvim`:
  - [ ] `[!TIP]`: `Hint` (cyan) -> `Success` (green)
  - [ ] `[!IMPORTANT]`: `Quote` (magenta) -> `Hint` (cyan)
  - [ ] `[!ABSTRACT]` / `[!SUMMARY]` / `[!TLDR]`: `Hint` (cyan) -> `Info` (blue)
  - [ ] `[!EXAMPLE]`: `Quote` (magenta) -> `Hint` (cyan)

## Block Quotes (`src/markdown/mod.rs`)

- [ ] Use `▋` (U+258B) instead of `▎` (U+258E) for quote bars
- [ ] Extend nested quote highlight cycle from 5 levels to 6 levels

## Code Blocks (`src/markdown/mod.rs`, `src/markdown/highlight.rs`)

- [ ] Fill the remaining space on the language header line with `█` (`language_border`) instead of `▄`
- [ ] Preserve and render `language_info` (trailing metadata after the language token in the opening fence info string)
- [ ] Disable `code_bg` background fill for `diff` code blocks (keep borders, match `disable_background = { 'diff' }`)

## Lists (`src/markdown/mod.rs`)

- [ ] Support parenthesis-style ordered list markers (`1)`, `2)`) in addition to `1.`

## Pipe Tables (`src/markdown/table.rs`)

- [ ] Wrap wide table cell contents across multiple lines instead of truncating with `…`
- [ ] Differentiate table header border highlight (top border, header pipes, delimiter row) from body border highlight (body pipes, bottom border)

## Headings (`src/markdown/mod.rs`)

- [ ] Evaluate matching `position = 'overlay'` icon indentation (left-pad by heading level) vs. current fixed 1-space pad
- [ ] Allow 1+ `=` / `-` characters for Setext heading underlines (currently requires `>= 3`)

## Links, Autolinks, Footnotes (`src/markdown/inline.rs`, `src/markdown/icons.rs`)

- [ ] Parse and render autolinks (`<https://...>` and `<user@example.com>`) with icons and concealed angle brackets
- [ ] Parse and render footnotes (`[^1]`, `[^note]`) with `󰯔` icon and Unicode superscript conversion

## Additional Inline & Block Features (`src/markdown/inline.rs`, `src/markdown/mod.rs`)

## Verification

- [ ] Add unit tests in `src/markdown/tests.rs` covering each aligned behavior, split/edge-case inputs, and non-ASCII UTF-8 boundaries
- [ ] Run `./scripts/check.sh`
