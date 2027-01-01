# harness

An interactive TUI (and headless `--goal`) AI coding agent written in Rust, equipped with `bash` (files & processes), `execute_code` (persistent stateful Python 3 REPL), and `skill` (model-driven skill loading), plus an OpenAI-compatible streaming client (including local MLX/oMLX servers).

## Features

- **Built-in tools**: `bash` for shell/file operations, `execute_code` for a persistent, stateful Python 3 REPL, and `skill` for loading advertised skills by exact ID.
- **OpenAI-compatible & local MLX**: Streams from OpenAI-compatible endpoints or local MLX/oMLX servers (`--mlx`).
- **Interactive TUI & headless mode**: Full `ratatui` terminal UI with markdown rendering, OSC 8 clickable links, sessions, themes, and headless `--goal` execution.
- **Safety & Plan Mode**: High-risk command detection, read-only Plan Mode allowlist, sensitive env-var scrubbing, and bounded tool timeouts/output.
- **Extensible components**: Project-local `.harness/components.json` and `.harness/bin/` commands with output filtering (`harness run`).
- **Per-user and per-project skills**: Discover `<skill-dir>/SKILL.md` files with YAML frontmatter from `~/.harness/skills/`, `~/.agents/skills/`, `.harness/skills/`, and `.agents/skills/`. Invoke via `/skills` with an interactive modal picker, `/` filtering, `v`/`Space` detail preview, and `<skill>` XML injection into agent turns. Eligible skills appear as ID/description metadata and load through the `skill` tool; set `disable-model-invocation: true` to keep a skill available only through explicit `/skills` invocation.
- **MCP (Model Context Protocol) servers**: Connect local `stdio` and remote Streamable `HTTP` MCP servers from `~/.harness/mcp.json` and `.harness/mcp.json`, including OAuth 2.1 PKCE sign-in (`/mcp login <name>`, `harness mcp login <name>`) with `0600` credential storage in `~/.harness/mcp-auth.json`.
- **Code intelligence**: Bundled zero-install Tree-sitter grammars (Rust, TypeScript, TSX, JavaScript, Python, Go, C, C++, Java, C#, Ruby, Bash) for outlines, symbol slices, repo maps, and syntax checks, with optional SCIP indexing for compiler-accurate `def`, `refs`, and `impls` queries.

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

Or select a named provider profile (built-in: `openai`, `openrouter`, `mlx`, `ollama`, `lmstudio`, or custom profiles in `~/.harness/providers.json`):

```sh
harness providers init          # create starter ~/.harness/providers.json
harness providers list          # list configured and built-in providers
harness -p openrouter           # use OpenRouter (after `harness login openrouter` or OPENROUTER_API_KEY)
harness -p ollama               # use local Ollama (http://localhost:11434/v1)
```

Run a headless multi-step goal:

```sh
harness --goal "Add unit tests for the parser and make sure cargo test passes" --verify "cargo test"
```

Resume the most recent session:

```sh
harness --continue
```

In the TUI, prefix input with `!` to run a local shell command (e.g. `!git status`). Successful output is shown in the transcript and injected into the agent's context; failures are shown only. Blocked while busy or in Plan Mode.

## Code Intelligence

Code intelligence is available through the Python REPL’s `h.code` façade and
through MCP tool discovery. Tree-sitter provides fresh structural outlines,
slices, repo maps, and syntax checks without setup. Configure SCIP indexes in
`.harness/scip.json` for compiler-accurate definitions and references. The
standalone `harness-code-server` MCP server exposes the same operations to MCP
clients.

```python
result = h.code.outline("src/main.rs")
print(result.summary())
```

Use `h.mcp.search()` and `h.mcp.call()` to discover and invoke code-intelligence
tools through the configured MCP manager.

## Configuration

| Environment Variable | CLI Flag | Description |
| --- | --- | --- |
| `OPENAI_API_KEY` | `--api-key` | API key for OpenAI-compatible endpoint |
| `OPENAI_BASE_URL` | `--base-url` | Base URL (default: `https://api.openai.com/v1`, or `http://localhost:8000/v1` with `--mlx`) |
| `OPENAI_MODEL` | `--model` | Model name (default: `gpt-4o`, auto-detected with `--mlx` or local/OpenRouter providers) |
| `HARNESS_PROVIDER` | `-p`, `--provider` | Named provider profile from `~/.harness/providers.json` (or built-in: `openai`, `openrouter`, `mlx`, `ollama`, `lmstudio`) |
| `OPENAI_REASONING_EFFORT` | `--reasoning-effort` | Reasoning effort: `none`, `minimal`, `low`, `medium`, `high`, `xhigh` |
| `HARNESS_THEME` | `--theme` | TUI theme: `ansi`, `dark`, `light` (auto-detects `dark`/`light` when omitted) |
| `HARNESS_DEBUG` | `--debug` | Enable file-backed debug logging |
| `HARNESS_DEBUG_LOG` | `--debug-log` | Custom debug log file path |
| `HARNESS_NO_UPDATE_CHECK` | `--no-update-check` | Disable background startup update check |
| `HARNESS_MCP_CONFIG` | `--mcp-config` | Additional MCP server config file merged on top of `~/.harness/mcp.json` and `.harness/mcp.json` |
| `HARNESS_MCP` | `--mcp-servers` | Comma-separated list of MCP server names to enable |
| `HARNESS_SCIP_INDEX` | `--scip-index` | Explicit SCIP index file (overrides discovery) |
| `HARNESS_NO_CODE_INTEL` | `--no-code-intel` | Disable code intelligence prompt guidance |
| `HARNESS_SCIP_AUTO` | `--scip-auto` | Opt in to background SCIP auto-indexing in the TUI |
| `HARNESS_RAW=1` | `harness run --raw` | Disable output filtering and show raw command output |

Run `harness --help` for the full list of options.

### Cross-event expectations

Pass `--expectations <path>` to load an explicit JSON v1 expectation pack. Harness reads and validates the file before provider or agent startup. A missing file, malformed JSON, unknown version or field, duplicate ID, empty required value, invalid matcher combination, or `max_reminders: 0` aborts startup with the path and reason. Without the flag, no pack is loaded.

```json
{
  "version": 1,
  "expectations": [
    {
      "id": "verify-after-edit",
      "trigger": {
        "tool": "bash",
        "argument_contains_any": ["git apply", "sed -i", "tee "],
        "result": "succeeded"
      },
      "require": {
        "tool": "bash",
        "argument_contains_any": ["cargo test", "./scripts/check.sh"],
        "result": "succeeded"
      },
      "reminder": "Run `cargo test` or `./scripts/check.sh` before finishing.",
      "max_reminders": 2
    }
  ]
}
```

Each matcher names a `tool`, exactly one of `argument_contains` or `argument_contains_any`, and a `result` of `succeeded`, `failed`, or `any`. Tool and argument matching uses Unicode lowercase values. Bash matchers inspect the typed `command` field, and `execute_code` matchers inspect `code`; unrelated JSON fields do not match. MCP matchers use the wire tool name and raw arguments only when they are a valid JSON object. Invalid builtin argument JSON cannot match argument substrings.

A successful trigger arms an expectation. A matching requirement disarms it, including when it was dormant or had a reminder pending. Satisfaction is processed before triggers, so one observation can satisfy an older expectation and arm another without re-arming itself. At a finish attempt, the earliest-armed open expectation produces at most one ephemeral trailing user message. The turn continues instead of running the Stop hook or completing. Reminder messages are not saved in history, emitted as agent events, or added to the tool-response stream.

Each armed episode has its own `max_reminders` budget. A budget is consumed only after the reminder continuation receives a successfully collected provider response. Cancellation, provider errors, and other aborted exits clear the undelivered reminder without consuming budget. Exhaustion allows that finish attempt to complete; a later trigger starts a fresh episode and budget. Reminder continuations also count toward the existing `max_turns` limit.

Background Bash jobs record no observation when spawned. Newly finished jobs are observed in ascending job ID order, exactly once. Only exit code zero succeeds; nonzero exits, missing exit codes, timeouts, and kills fail. State is in memory and resets on agent creation, history clearing, and session resume. The goal-mode `--verify` command runs outside the tool-result path and does not satisfy expectations in v1.

See `crates/harness-agent/tests/fixtures/expectations-harness.json` for a reference pack covering edits, dependency changes, and verification-failure recovery.

### Hooks

User hooks live in `~/.harness/hooks.json` and are never loaded from the working directory. Each hook is a shell command that receives a JSON event on stdin:

```json
{
  "hooks": {
    "SessionStart": [{"command": "~/.harness/hooks/notify.sh"}],
    "PreToolUse":  [{"command": "~/.harness/hooks/check.sh", "timeout_s": 10}],
    "PostToolUse": ["~/.harness/hooks/log.sh"],
    "Stop":        ["~/.harness/hooks/notify.sh"]
  }
}
```

`PreToolUse` is the only blocking event: exit code 2 blocks the tool call and the hook's stderr (or stdout) is sent to the model as the reason. Any other non-zero exit, timeout, or spawn failure is a warning logged to the debug log and never blocks. Timeouts clamp to 1–120 s (default 15 s).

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
