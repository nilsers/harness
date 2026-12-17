# Markdown Rendering Alignment with `render-markdown.nvim`

Checklist of mismatches and missing features found when comparing `src/markdown/` against `~/workspace/github/render-markdown.nvim`.

## Callouts (`src/markdown/callout.rs`)

- [x] Add missing `[!HINT]` callout (`󰌶` / `✦`, title `Hint`, tone `Success`)
- [x] Add missing `[!ATTENTION]` callout (`󰀪` / `⚠`, title `Attention`, tone `Warn`)
- [x] Preserve individual default titles for callout aliases instead of collapsing them:
  - [x] `[!SUMMARY]` -> `Summary`, `[!TLDR]` -> `Tldr` (currently `Abstract`)
  - [x] `[!CHECK]` -> `Check`, `[!DONE]` -> `Done` (currently `Success`)
  - [x] `[!HELP]` -> `Help`, `[!FAQ]` -> `Faq` (currently `Question`)
  - [x] `[!FAIL]` -> `Fail`, `[!MISSING]` -> `Missing` (currently `Failure`)
  - [x] `[!ERROR]` -> `Error` (currently `Danger`)
  - [x] `[!CITE]` -> `Cite` (currently `Quote`)
- [x] Align callout tones/highlights with `render-markdown.nvim`:
  - [x] `[!TIP]`: `Hint` (cyan) -> `Success` (green)
  - [x] `[!IMPORTANT]`: `Quote` (magenta) -> `Hint` (cyan)
  - [x] `[!ABSTRACT]` / `[!SUMMARY]` / `[!TLDR]`: `Hint` (cyan) -> `Info` (blue)
  - [x] `[!EXAMPLE]`: `Quote` (magenta) -> `Hint` (cyan)

## Block Quotes (`src/markdown/mod.rs`)

- [x] Use `▋` (U+258B) instead of `▎` (U+258E) for quote bars
- [x] Extend nested quote highlight cycle from 5 levels to 6 levels

## Code Blocks (`src/markdown/mod.rs`, `src/markdown/highlight.rs`)

- [x] Fill the remaining space on the language header line with `█` (`language_border`) instead of `▄`
- [x] Preserve and render `language_info` (trailing metadata after the language token in the opening fence info string)
- [x] Disable `code_bg` background fill for `diff` code blocks (keep borders, match `disable_background = { 'diff' }`)

## Lists (`src/markdown/mod.rs`)

- [x] Support parenthesis-style ordered list markers (`1)`, `2)`) in addition to `1.`

## Pipe Tables (`src/markdown/table.rs`)

- [x] Wrap wide table cell contents across multiple lines instead of truncating with `…`
- [x] Differentiate table header border highlight (top border, header pipes, delimiter row) from body border highlight (body pipes, bottom border)

## Headings (`src/markdown/mod.rs`)

- [x] Evaluate matching `position = 'overlay'` icon indentation (left-pad by heading level) vs. current fixed 1-space pad
- [x] Allow 1+ `=` / `-` characters for Setext heading underlines (currently requires `>= 3`)

## Links, Autolinks, Footnotes (`src/markdown/inline.rs`, `src/markdown/icons.rs`)

- [x] Parse and render autolinks (`<https://...>` and `<user@example.com>`) with icons and concealed angle brackets
- [x] Parse and render footnotes (`[^1]`, `[^note]`) with `󰯔` icon and Unicode superscript conversion

## Additional Inline & Block Features (`src/markdown/inline.rs`, `src/markdown/mod.rs`)

## Verification

- [x] Add unit tests in `src/markdown/tests.rs` covering each aligned behavior, split/edge-case inputs, and non-ASCII UTF-8 boundaries
- [x] Run `./scripts/check.sh`
