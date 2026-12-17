# harness

An interactive TUI (and headless `--goal`) AI coding agent written in Rust, equipped with two complementary tools—`bash` (files & processes) and `execute_code` (persistent stateful Python 3 REPL)—and an OpenAI-compatible streaming client (including local MLX/oMLX servers).

## Features

- **Two-tool design**: `bash` for shell/file operations and `execute_code` for a persistent, stateful Python 3 REPL.
- **OpenAI-compatible & local MLX**: Streams from OpenAI-compatible endpoints or local MLX/oMLX servers (`--mlx`).
- **Interactive TUI & headless mode**: Full `ratatui` terminal UI with markdown rendering, OSC 8 clickable links, sessions, themes, and headless `--goal` execution.
- **Safety & Plan Mode**: High-risk command detection, read-only Plan Mode allowlist, sensitive env-var scrubbing, and bounded tool timeouts/output.
- **Extensible components**: Project-local `.harness/components.json` and `.harness/bin/` commands with output filtering (`harness run`).
- **Per-user and per-project skills**: Discover `<skill-dir>/SKILL.md` files with YAML frontmatter from `~/.harness/skills/`, `~/.agents/skills/`, `.harness/skills/`, and `.agents/skills/`. Invoke via `/skills` with an interactive modal picker, `/` filtering, `v`/`Space` detail preview, and `<skill>` XML injection into agent turns (zero system-prompt overhead).
- **MCP (Model Context Protocol) servers**: Connect local `stdio` and remote Streamable `HTTP` MCP servers from `~/.harness/mcp.json` and `.harness/mcp.json`, including OAuth 2.1 PKCE sign-in (`/mcp login <name>`, `harness mcp login <name>`) with `0600` credential storage in `~/.harness/mcp-auth.json`.

## Installation

### macOS (Apple Silicon)

```sh
mkdir -p ~/.local/bin
curl -fsSL https://github.com/nilsers/harness/releases/latest/download/harness-macos-aarch64 -o ~/.local/bin/harness
chmod +x ~/.local/bin/harness
```

### Linux (x86_64)

```sh
mkdir -p ~/.local/bin
curl -fsSL https://github.com/nilsers/harness/releases/latest/download/harness-linux-x86_64 -o ~/.local/bin/harness
chmod +x ~/.local/bin/harness
```

Make sure `~/.local/bin` is on your `PATH` (or install to `/usr/local/bin/harness` instead).

### Verify checksum (optional)

Each release also includes `.tar.gz` archives and `.sha256` checksums:

```sh
# Replace harness-macos-aarch64 with harness-linux-x86_64 on Linux
curl -fsSLO https://github.com/nilsers/harness/releases/latest/download/harness-macos-aarch64.tar.gz
curl -fsSLO https://github.com/nilsers/harness/releases/latest/download/harness-macos-aarch64.tar.gz.sha256
shasum -a 256 -c harness-macos-aarch64.tar.gz.sha256
```

### Upgrading

`harness` checks for new releases in the background on startup (at most once every 24 hours) and shows a toast notification when an update is available.

To upgrade in place (with SHA-256 checksum verification and atomic binary replacement):

```sh
harness upgrade
```

Other upgrade options:

```sh
harness upgrade --check           # check without installing
harness upgrade --version 0.6.0   # install a specific release
harness upgrade --force           # reinstall current version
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
| `HARNESS_MCP_CONFIG` | `--mcp-config` | Additional MCP server config file merged on top of `~/.harness/mcp.json` and `.harness/mcp.json` |
| `HARNESS_MCP` | `--mcp-servers` | Comma-separated list of MCP server names to enable |

Run `harness --help` for the full list of options.

## Development

Install the git pre-commit hook once:

```sh
./scripts/setup-hooks.sh
```

Run the full verification gate (repo rules, formatting, clippy, tests, `cargo-deny`, and semver checks):

```sh
./scripts/check.sh
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for architecture rules, lint budgets, and release guidelines.

## License

Licensed under the [MIT License](LICENSE).
