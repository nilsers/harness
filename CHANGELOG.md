# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Model-adaptive context window resolution (`/v1/models` metadata, built-in model table, `--context-window`, `/context`, and runtime 400-error self-correction) with proportional compaction & tool-output scaling, reasoning-aware pre-flight token accounting, and TUI context window badges [#ae60e96]

## [0.6.0] – 2026-12-13

### Added

- Per-user and per-project skills support (`/skills` modal picker, XML invocation, zero system-prompt overhead) [#skills]

## [0.5.0] – 2026-12-13

### Added

- Show harness version in topbar [#3ae9d70]

### Changed

- Update AGENTS.md Release section to match current script behavior [#7e6a02f]

## [0.4.1] – 2026-12-13

### Changed

- Move release.sh into scripts/ and add local_release.sh [#5f7d26f]

## [0.4.0] – 2026-12-13

### Added

- `/upgrade` slash command to check for newer harness versions [#746e182]

## [0.3.1] – 2026-12-13

### Changed

- Move general behavioral rules from AGENTS.md into the system prompt; added auto-trigger for Release workflow [#ae8cf0d]

## [0.3.0] – 2026-12-13

### Added

- `/history` slash command to display recent user input history [#13e299f]

## [0.2.0] – 2026-12-13

### Added
- `harness upgrade` subcommand with SHA-256 checksum verification, atomic binary replacement, and 24-hour background startup update check [#74c3799]
- Clickable OSC 8 terminal hyperlinks for markdown links [#510176e]
- `README.md` with `curl` installation instructions [#891f9d9]

### Fixed
- Grant `contents: write` permission to `create-release` GitHub Actions job [#c9bd0c8]

## [0.1.0] – 2026-12-13

### Added
- `.env.example` with harness-specific environment variables [#14d1406]

### Changed
- Standardized compaction prompts and raised default token limit [#88fa59f]

### Removed
- 468 trivial comments across 41 files [#58aa76c]
