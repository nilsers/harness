# harness

An interactive TUI (and headless `--goal`) AI coding agent written in Rust, equipped with two complementary tools—`bash` (files & processes) and `execute_code` (persistent stateful Python 3 REPL)—and an OpenAI-compatible streaming client (including local MLX/oMLX servers).

## Features

- **Two-tool design**: `bash` for shell/file operations and `execute_code` for a persistent, stateful Python 3 REPL.
- **OpenAI-compatible & local MLX**: Streams from OpenAI-compatible endpoints or local MLX/oMLX servers (`--mlx`).
- **Interactive TUI & headless mode**: Full `ratatui` terminal UI with markdown rendering, OSC 8 clickable links, sessions, themes, and headless `--goal` execution.
- **Safety & Plan Mode**: High-risk command detection, read-only Plan Mode allowlist, sensitive env-var scrubbing, and bounded tool timeouts/output.
- **Extensible components**: Project-local `.harness/components.json` and `.harness/bin/` commands with output filtering (`harness run`).
- **Per-user and per-project skills**: Discover `<skill-dir>/SKILL.md` files with YAML frontmatter from `~/.harness/skills/`, `~/.agents/skills/`, `.harness/skills/`, and `.agents/skills/`. Invoke via `/skills` with an interactive modal picker, `/` filtering, `v`/`Space` detail preview, and `<skill>` XML injection into agent turns (zero system-prompt overhead).

## Installation

> While this repository is private, downloading prebuilt releases requires an authenticated [GitHub CLI (`gh`)](https://cli.github.com/).

### macOS (Apple Silicon)

```sh
mkdir -p ~/.local/bin
gh release download -R nilsers/harness -p harness-macos-aarch64 -O ~/.local/bin/harness --clobber
chmod +x ~/.local/bin/harness
```

### Linux (x86_64)

```sh
mkdir -p ~/.local/bin
gh release download -R nilsers/harness -p harness-linux-x86_64 -O ~/.local/bin/harness --clobber
chmod +x ~/.local/bin/harness
```

Make sure `~/.local/bin` is on your `PATH` (or install to `/usr/local/bin/harness` instead).

### Verify checksum (optional)

Each release also includes `.tar.gz` archives and `.sha256` checksums:

```sh
# Replace harness-macos-aarch64 with harness-linux-x86_64 on Linux
gh release download -R nilsers/harness -p 'harness-macos-aarch64.tar.gz*' --clobber
shasum -a 256 -c harness-macos-aarch64.tar.gz.sha256
```

### Upgrading

`harness` checks for new releases in the background on startup (at most once every 24 hours) and shows a toast notification when an update is available.

To upgrade in place (with SHA-256 checksum verification and atomic binary replacement):

```sh
# While the repository is private, pass GITHUB_TOKEN or GH_TOKEN:
GITHUB_TOKEN=$(gh auth token) harness upgrade
```

Other upgrade options:

```sh
GITHUB_TOKEN=$(gh auth token) harness upgrade --check           # check without installing
GITHUB_TOKEN=$(gh auth token) harness upgrade --version 0.2.0   # install a specific release
GITHUB_TOKEN=$(gh auth token) harness upgrade --force           # reinstall current version
```

### From source

```sh
git clone https://github.com/nilsers/harness.git
cd harness
cargo install --path .
```

## Quick Start

Configure an OpenAI-compatible API key (see [`.env.example`](.env.example)):

```sh
export OPENAI_API_KEY="your-api-key"
export OPENAI_MODEL="gpt-4o"
harness
```

Or connect to a local MLX / oMLX server (defaults to `http://localhost:8000/v1`):

```sh
harness --mlx
```

Run a headless multi-step goal:

```sh
harness --goal "Add unit tests for the parser and make sure cargo test passes" --verify "cargo test"
```

Resume the most recent session:

```sh
harness --continue
```

## Configuration

| Environment Variable | CLI Flag | Description |
| --- | --- | --- |
| `OPENAI_API_KEY` | `--api-key` | API key for OpenAI-compatible endpoint |
| `OPENAI_BASE_URL` | `--base-url` | Base URL (default: `https://api.openai.com/v1`, or `http://localhost:8000/v1` with `--mlx`) |
| `OPENAI_MODEL` | `--model` | Model name (default: `gpt-4o`, auto-detected with `--mlx`) |
| `OPENAI_REASONING_EFFORT` | `--reasoning-effort` | Reasoning effort: `none`, `minimal`, `low`, `medium`, `high` |
| `HARNESS_THEME` | `--theme` | TUI theme: `ansi`, `dark`, `light` |
| `HARNESS_DEBUG` | `--debug` | Enable file-backed debug logging |
| `HARNESS_DEBUG_LOG` | `--debug-log` | Custom debug log file path |
| `HARNESS_NO_UPDATE_CHECK` | `--no-update-check` | Disable background startup update check |

Run `harness --help` for the full list of options.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```
