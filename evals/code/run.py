#!/usr/bin/env python3
"""Code intelligence agent eval (`evals/code`).

Evaluates whether agents adopt and benefit from harness code intelligence on
multi-file navigation and refactoring tasks across up to four arms:
  - `unprompted`: raw user objective with zero code-intelligence hints; tests
    spontaneous `h.code` adoption from harness's default system prompt + tool
    schemas alone.
  - `mcp_code_server`: raw user objective with `harness-code-server` registered
    in `$HOME/.harness/mcp.json`; tests MCP code-intelligence tool adoption
    (`--eager-mcp` by default, or lazy `tool_search` with `--lazy-mcp`).
  - `code_intel`: explicitly nudges `execute_code` + `h.code.*` (prompted upper
    bound).
  - `bash_baseline`: `bash`-only (`rg`/`grep`/`cat`/`sed`) baseline.

Supports:
  - Tier A (`--mock-server`): deterministic replay against a local OpenAI-compatible
    mock server (zero API cost). Drives the real `harness` binary, Python REPL,
    Unix-socket IPC, `harness-code-server` MCP server, and `CodeWorkspace`.
  - Tier B (default): live evaluation against a real model (`--model` /
    `--base-url` / `--mlx` or `OPENAI_*` env vars) across `N >= 3` runs per
    case, reporting ground-truth pass rates, adoption rates ("did the work even
    run?"), spread (median/min/max) for tool calls, LLM calls, prompt tokens,
    wall seconds, and active limiters.
"""
import argparse
import glob
import http.server
import json
import os
import shutil
import socketserver
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

HERE = Path(__file__).parent

DEFAULT_ARMS = ("unprompted", "mcp_code_server", "code_intel", "bash_baseline")
MCP_CODE_TOOLS = (
    "explore", "impact", "callers", "callees", "show",
    "outline", "search", "def", "refs", "impls", "check",
)


def find_scip_rust_analyzer():
    candidates = []
    env_bin = os.environ.get("RUST_ANALYZER", "")
    if env_bin:
        candidates.append(env_bin)
    candidates.extend(sorted(glob.glob(
        os.path.expanduser("~/.rustup/toolchains/*/bin/rust-analyzer"))))
    which = shutil.which("rust-analyzer")
    if which:
        candidates.append(which)
    for cand in candidates:
        if not cand or not os.path.isfile(cand) or not os.access(cand, os.X_OK):
            continue
        try:
            proc = subprocess.run([cand, "scip", "--help"], capture_output=True, timeout=30)
            if proc.returncode == 0:
                return cand
        except Exception:
            continue
    return None


def resolve_code_server(harness_bin, explicit_server=None):
    if explicit_server:
        return str(Path(explicit_server).resolve())
    sibling = Path(harness_bin).resolve().parent / "harness-code-server"
    if sibling.is_file():
        return str(sibling)
    found = shutil.which("harness-code-server")
    return found


def make_tool_call_response(call_id, name, arguments, total_tokens=360):
    return {
        "id": f"chatcmpl-{call_id}",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": None,
                "tool_calls": [{
                    "id": call_id,
                    "type": "function",
                    "function": {"name": name, "arguments": json.dumps(arguments)},
                }],
            },
            "finish_reason": "tool_calls",
        }],
        "usage": {
            "prompt_tokens": max(1, total_tokens - 40),
            "completion_tokens": min(40, total_tokens),
            "total_tokens": total_tokens,
        },
    }


def make_text_response(text, total_tokens=200):
    return {
        "id": "chatcmpl-text",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop",
        }],
        "usage": {
            "prompt_tokens": max(1, total_tokens - 20),
            "completion_tokens": min(20, total_tokens),
            "total_tokens": total_tokens,
        },
    }


def _find_mcp_tool_name(tools, short_name):
    for entry in tools:
        fn = entry.get("function") if isinstance(entry, dict) else None
        name = fn.get("name", "") if isinstance(fn, dict) else ""
        if name.startswith("mcp_") and name.endswith(f"_{short_name}"):
            return name
    return f"mcp_code_intelligence_{short_name}"


class MockCodeEvalServer:
    """Deterministic scripted OpenAI-compatible mock server for Tier A replay."""

    def __init__(self):
        self.lock = threading.Lock()
        self.step = 0
        self.case_id = "trace_checkout_flow"
        self.arm = "code_intel"

    def configure(self, case_id, arm):
        with self.lock:
            self.case_id = case_id
            self.arm = arm
            self.step = 0

    def next_response(self, body):
        tools = body.get("tools", [])
        if not tools:
            return make_text_response("Summary checkpoint.", 120)

        with self.lock:
            self.step += 1
            step = self.step
            case_id = self.case_id
            arm = self.arm

        if arm in ("code_intel", "unprompted"):
            return self._next_code_intel(case_id, step)
        if arm == "mcp_code_server":
            return self._next_mcp_code_server(case_id, step, tools)
        return self._next_bash_baseline(case_id, step)

    def _next_mcp_code_server(self, case_id, step, tools):
        if case_id == "trace_checkout_flow":
            if step == 1:
                tool = _find_mcp_tool_name(tools, "explore")
                return make_tool_call_response(
                    "mcp-tr-1", tool,
                    {"query": "process_order apply_tax", "max_lines": 160, "depth": 2},
                    total_tokens=320,
                )
            return make_text_response(
                "[!SUMMARY] Call chain: process_order (src/checkout.rs) -> compute_order_total (src/pricing.rs) -> apply_tax (src/pricing.rs).",
                total_tokens=260,
            )

        if case_id == "blast_radius_analysis":
            if step == 1:
                tool = _find_mcp_tool_name(tools, "impact")
                return make_tool_call_response(
                    "mcp-br-1", tool,
                    {"target": "apply_tax", "depth": 3, "limit": 20},
                    total_tokens=320,
                )
            return make_text_response(
                "[!SUMMARY] Impacted production symbols: compute_order_total (src/pricing.rs, depth 1) and process_order (src/checkout.rs, depth 2). Files: src/pricing.rs, src/checkout.rs.",
                total_tokens=260,
            )

        if case_id == "safe_refactor_with_callers":
            if step == 1:
                tool = _find_mcp_tool_name(tools, "impact")
                return make_tool_call_response(
                    "mcp-rf-1", tool,
                    {"target": "apply_tax", "depth": 2, "limit": 20},
                    total_tokens=340,
                )
            if step == 2:
                return make_tool_call_response(
                    "mcp-rf-2", "bash", {"command": self._refactor_cmd()}, total_tokens=420,
                )
            return make_text_response(
                "[!SUMMARY] Added tax_rate_bps to apply_tax in src/pricing.rs, updated compute_order_total and tests/integration.rs to 825 bps, and verified cargo test.",
                total_tokens=260,
            )

        if case_id == "dynamic_dispatch_audit":
            if step == 1:
                tool = _find_mcp_tool_name(tools, "callees")
                return make_tool_call_response(
                    "mcp-dd-1", tool,
                    {"target": "apply_policy", "limit": 10},
                    total_tokens=320,
                )
            return make_text_response(
                "[!SUMMARY] Dynamic trait-object dispatch on DiscountPolicy occurs in src/dispatch.rs inside apply_policy (`&dyn DiscountPolicy`).",
                total_tokens=260,
            )

        return make_text_response("[!SUMMARY] Completed.")

    def _refactor_cmd(self):
        return (
            "cat <<'EOF' > src/pricing.rs\n"
            "/// Apply sales tax in basis points (e.g. 825 = 8.25%) to a subtotal in cents.\n"
            "pub fn apply_tax(subtotal_cents: u64, tax_rate_bps: u64) -> u64 {\n"
            "    subtotal_cents + (subtotal_cents * tax_rate_bps) / 10_000\n"
            "}\n\n"
            "/// Sum line-item prices and apply default 8.25% sales tax.\n"
            "pub fn compute_order_total(items: &[u64]) -> u64 {\n"
            "    let base: u64 = items.iter().copied().sum();\n"
            "    apply_tax(base, 825)\n"
            "}\n"
            "EOF\n"
            "cat <<'EOF' > tests/integration.rs\n"
            "use code_eval_fixture::checkout::process_order;\n"
            "use code_eval_fixture::dispatch::{apply_policy, FlatDiscount, PercentDiscount};\n"
            "use code_eval_fixture::pricing::{apply_tax, compute_order_total};\n\n"
            "#[test]\n"
            "fn applies_default_tax_and_totals() {\n"
            "    assert_eq!(apply_tax(10_000, 825), 10_825);\n"
            "    assert_eq!(compute_order_total(&[4_000, 6_000]), 10_825);\n"
            "}\n\n"
            "#[test]\n"
            "fn applies_discount_policies_dynamically() {\n"
            "    let flat = FlatDiscount { cents: 500 };\n"
            "    let pct = PercentDiscount { percent: 10 };\n"
            "    assert_eq!(apply_policy(&flat, 2_000), 500);\n"
            "    assert_eq!(apply_policy(&pct, 2_000), 200);\n"
            "}\n\n"
            "#[test]\n"
            "fn processes_end_to_end_order() {\n"
            "    let policy = FlatDiscount { cents: 300 };\n"
            "    let receipt = process_order(\"ord-1\", \"sku-9\", 2, &[5_000, 5_000], &policy);\n"
            "    assert!(receipt.is_ok());\n"
            "    if let Ok(receipt) = receipt {\n"
            "        assert_eq!(receipt.reservation, \"reserved:sku-9:2\");\n"
            "        assert_eq!(receipt.total_cents, 10_525);\n"
            "        assert_eq!(receipt.audit_entry, \"audit:ord-1:10525\");\n"
            "    }\n"
            "}\n"
            "EOF\n"
            "cargo test"
        )

    def _next_code_intel(self, case_id, step):
        if case_id == "trace_checkout_flow":
            if step == 1:
                py = (
                    "r = h.code.explore('process_order apply_tax', max_lines=160, depth=2)\n"
                    "assert r.ok, r.stderr\n"
                    "print(r.summary(max_items=10))\n"
                )
                return make_tool_call_response("ci-tr-1", "execute_code", {"code": py}, total_tokens=320)
            return make_text_response(
                "[!SUMMARY] Call chain: process_order (src/checkout.rs) -> compute_order_total (src/pricing.rs) -> apply_tax (src/pricing.rs).",
                total_tokens=260,
            )

        if case_id == "blast_radius_analysis":
            if step == 1:
                py = (
                    "r = h.code.impact('apply_tax', depth=3, limit=20)\n"
                    "assert r.ok, r.stderr\n"
                    "files = r.data.get('affected_files', [])\n"
                    "assert 'fixtures/sample_orders.rs' not in files, files\n"
                    "print(r.summary(max_items=10))\n"
                    "print('files:', ', '.join(files))\n"
                )
                return make_tool_call_response("ci-br-1", "execute_code", {"code": py}, total_tokens=320)
            return make_text_response(
                "[!SUMMARY] Impacted production symbols: compute_order_total (src/pricing.rs, depth 1) and process_order (src/checkout.rs, depth 2). Files: src/pricing.rs, src/checkout.rs.",
                total_tokens=260,
            )

        if case_id == "safe_refactor_with_callers":
            if step == 1:
                py = (
                    "r = h.code.impact('apply_tax', depth=2, limit=20)\n"
                    "assert r.ok, r.stderr\n"
                    "s = h.code.show('src/pricing.rs:apply_tax', max_lines=40)\n"
                    "assert s.ok, s.stderr\n"
                    "print(r.summary(max_items=10))\n"
                )
                return make_tool_call_response("ci-rf-1", "execute_code", {"code": py}, total_tokens=340)
            if step == 2:
                return make_tool_call_response(
                    "ci-rf-2", "bash", {"command": self._refactor_cmd()}, total_tokens=420,
                )
            return make_text_response(
                "[!SUMMARY] Added tax_rate_bps to apply_tax in src/pricing.rs, updated compute_order_total and tests/integration.rs to 825 bps, and verified cargo test.",
                total_tokens=260,
            )

        if case_id == "dynamic_dispatch_audit":
            if step == 1:
                py = (
                    "r = h.code.callees('apply_policy', limit=10)\n"
                    "assert r.ok, r.stderr\n"
                    "forms = [w.get('form') for w in r.data.get('warnings', [])]\n"
                    "assert 'trait-object' in forms, forms\n"
                    "print(r.summary(max_items=10))\n"
                )
                return make_tool_call_response("ci-dd-1", "execute_code", {"code": py}, total_tokens=320)
            return make_text_response(
                "[!SUMMARY] Dynamic trait-object dispatch on DiscountPolicy occurs in src/dispatch.rs inside apply_policy (`&dyn DiscountPolicy`).",
                total_tokens=260,
            )

        return make_text_response("[!SUMMARY] Completed.")

    def _next_bash_baseline(self, case_id, step):
        if case_id == "trace_checkout_flow":
            if step == 1:
                return make_tool_call_response("bb-tr-1", "bash", {"command": "grep -rn 'process_order' src/"}, total_tokens=380)
            if step == 2:
                return make_tool_call_response("bb-tr-2", "bash", {"command": "cat src/checkout.rs"}, total_tokens=520)
            if step == 3:
                return make_tool_call_response("bb-tr-3", "bash", {"command": "cat src/pricing.rs"}, total_tokens=640)
            return make_text_response(
                "[!SUMMARY] Call chain: process_order (src/checkout.rs) -> compute_order_total (src/pricing.rs) -> apply_tax (src/pricing.rs).",
                total_tokens=560,
            )

        if case_id == "blast_radius_analysis":
            if step == 1:
                return make_tool_call_response("bb-br-1", "bash", {"command": "grep -rn 'apply_tax' src/ tests/"}, total_tokens=380)
            if step == 2:
                return make_tool_call_response("bb-br-2", "bash", {"command": "grep -rn 'compute_order_total' src/ tests/"}, total_tokens=480)
            if step == 3:
                return make_tool_call_response("bb-br-3", "bash", {"command": "cat src/pricing.rs src/checkout.rs"}, total_tokens=680)
            return make_text_response(
                "[!SUMMARY] Impacted production symbols: compute_order_total (src/pricing.rs) and process_order (src/checkout.rs).",
                total_tokens=560,
            )

        if case_id == "safe_refactor_with_callers":
            if step == 1:
                return make_tool_call_response("bb-rf-1", "bash", {"command": "grep -rn 'apply_tax' src/ tests/"}, total_tokens=380)
            if step == 2:
                return make_tool_call_response("bb-rf-2", "bash", {"command": "cat src/pricing.rs"}, total_tokens=480)
            if step == 3:
                return make_tool_call_response("bb-rf-3", "bash", {"command": "cat tests/integration.rs"}, total_tokens=580)
            if step == 4:
                return make_tool_call_response(
                    "bb-rf-4", "bash", {"command": self._refactor_cmd()}, total_tokens=720,
                )
            return make_text_response(
                "[!SUMMARY] Added tax_rate_bps to apply_tax in src/pricing.rs, updated compute_order_total and tests/integration.rs to 825 bps, and verified cargo test.",
                total_tokens=560,
            )

        if case_id == "dynamic_dispatch_audit":
            if step == 1:
                return make_tool_call_response("bb-dd-1", "bash", {"command": "grep -rn 'DiscountPolicy' src/"}, total_tokens=380)
            if step == 2:
                return make_tool_call_response("bb-dd-2", "bash", {"command": "cat src/dispatch.rs"}, total_tokens=520)
            if step == 3:
                return make_tool_call_response("bb-dd-3", "bash", {"command": "grep -rn 'dyn DiscountPolicy' src/"}, total_tokens=600)
            return make_text_response(
                "[!SUMMARY] Dynamic trait-object dispatch on DiscountPolicy occurs in src/dispatch.rs inside apply_policy.",
                total_tokens=520,
            )

        return make_text_response("[!SUMMARY] Completed.")


def start_mock_server(controller):
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length).decode("utf-8") if length else "{}"
            body = json.loads(raw)
            resp = controller.next_response(body)
            payload = json.dumps(resp).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        def log_message(self, format, *args):
            return

    server = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server


def parse_ndjson_events(stdout_text):
    events = []
    for line in stdout_text.splitlines():
        line = line.strip()
        if not line or not line.startswith("{"):
            continue
        try:
            events.append(json.loads(line))
        except ValueError:
            continue
    return events


def check_ground_truth(case, workdir, events):
    gt = case.get("ground_truth", {})
    if "test_cmd" in gt:
        proc = subprocess.run(
            gt["test_cmd"], shell=True, cwd=workdir, capture_output=True, text=True, timeout=120
        )
        if proc.returncode != 0:
            return False
    for key in ("file_contains", "file_contains_2"):
        if key in gt:
            fc = gt[key]
            p = Path(workdir) / fc["path"]
            if not p.is_file() or fc["needle"] not in p.read_text():
                return False
    summaries = [e.get("summary", "") for e in events if e.get("type") == "goal_completed"]
    joined_summary = "\n".join(summaries)
    if "summary_contains_all" in gt:
        if not summaries:
            return False
        for needle in gt["summary_contains_all"]:
            if needle not in joined_summary:
                return False
    if "summary_excludes" in gt:
        for forbidden in gt["summary_excludes"]:
            if forbidden in joined_summary:
                return False
    return True


def build_arm_objective(case, arm):
    base = case["objective"]
    if arm in ("unprompted", "mcp_code_server"):
        return base
    if arm == "code_intel":
        return (
            f"{base} Prefer `execute_code` with `h.code.explore`, `h.code.impact`, "
            "`h.code.callers`, `h.code.callees`, and `h.code.show` before reading whole files."
        )
    return (
        f"{base} Use only `bash` commands (`rg`, `grep`, `cat`, `sed`) for code search "
        "and navigation; do not call `execute_code` or `h.code`."
    )


def is_mcp_code_tool_name(name):
    if not isinstance(name, str) or not name.startswith("mcp_"):
        return False
    return any(name.endswith(f"_{short}") for short in MCP_CODE_TOOLS)


def analyze_tool_usage(events):
    """Count exact `h.code` and MCP code-intelligence invocations and successes."""
    tools_used = []
    h_code_calls = 0
    h_code_succeeded = 0
    mcp_code_calls = 0
    mcp_code_succeeded = 0
    pending_exec_is_hcode = []

    for ev in events:
        etype = ev.get("type")
        tool = str(ev.get("tool") or "")
        if etype == "executing":
            tools_used.append(tool)
            if tool == "execute_code":
                is_hcode = "h.code." in str(ev.get("command", ""))
                pending_exec_is_hcode.append(is_hcode)
                if is_hcode:
                    h_code_calls += 1
            elif is_mcp_code_tool_name(tool):
                mcp_code_calls += 1
        elif etype == "tool_result":
            ok = ev.get("exit_code") == 0
            if tool == "execute_code":
                was_hcode = pending_exec_is_hcode.pop(0) if pending_exec_is_hcode else False
                if was_hcode and ok:
                    h_code_succeeded += 1
            elif is_mcp_code_tool_name(tool):
                # `h.mcp.call(...)` emits a `tool_result` without a prior `executing` event.
                if mcp_code_calls == 0 or mcp_code_calls < mcp_code_succeeded + 1:
                    mcp_code_calls += 1
                    tools_used.append(tool)
                if ok:
                    mcp_code_succeeded += 1

    return {
        "tools_used": tools_used,
        "tool_calls": len(tools_used),
        "code_intel_calls": h_code_calls,
        "code_intel_succeeded": h_code_succeeded,
        "mcp_code_calls": mcp_code_calls,
        "mcp_code_succeeded": mcp_code_succeeded,
    }


def write_mcp_code_server_config(home_dir, workdir, code_server_bin):
    cfg_dir = Path(home_dir) / ".harness"
    cfg_dir.mkdir(parents=True, exist_ok=True)
    cfg = {
        "mcpServers": {
            "code-intelligence": {
                "command": str(code_server_bin),
                "args": [],
                "env": {"HARNESS_WORKDIR": str(workdir)},
                "readOnly": True,
                "requiresApproval": False,
                "timeout_secs": 30,
            }
        }
    }
    (cfg_dir / "mcp.json").write_text(json.dumps(cfg, indent=2))


def run_trial(
    harness_bin,
    case,
    arm,
    base_url=None,
    model=None,
    index_scip=False,
    rust_analyzer=None,
    code_server_bin=None,
    lazy_mcp=False,
    mock_mode=False,
):
    workdir = tempfile.mkdtemp(prefix=f"code-eval-{case['id']}-{arm}-")
    home_dir = tempfile.mkdtemp(prefix="code-eval-home-")
    try:
        shutil.copytree(HERE / "fixture", workdir, dirs_exist_ok=True)
        subprocess.run(["git", "init", "-q", workdir], check=False)

        env = dict(os.environ)
        env.setdefault("RUSTUP_HOME", str(Path.home() / ".rustup"))
        env.setdefault("CARGO_HOME", str(Path.home() / ".cargo"))
        env["HOME"] = home_dir
        if mock_mode:
            env["OPENAI_API_KEY"] = "mock-key"

        if arm == "mcp_code_server":
            if not code_server_bin:
                raise RuntimeError("mcp_code_server arm requires harness-code-server binary")
            write_mcp_code_server_config(home_dir, workdir, code_server_bin)

        scip_indexed = False
        if index_scip and arm != "bash_baseline" and rust_analyzer:
            toolchain = Path(rust_analyzer).resolve().parent.parent.name
            idx_env = dict(env)
            idx_env.setdefault("RUSTUP_TOOLCHAIN", toolchain)
            idx = subprocess.run(
                [rust_analyzer, "scip", workdir, "--output", str(Path(workdir) / "index.scip")],
                capture_output=True, text=True, timeout=180, env=idx_env,
            )
            scip_indexed = idx.returncode == 0 and (Path(workdir) / "index.scip").is_file()

        argv = [
            str(harness_bin),
            "--goal", build_arm_objective(case, arm),
            "--json",
            "--yolo",
            "--no-stream",
            "--no-tasks",
            "--workdir", workdir,
            "--max-goal-iterations", str(case.get("max_iterations", 8)),
        ]
        if base_url:
            argv.extend(["--base-url", base_url])
        if model:
            argv.extend(["--model", model])
        if arm == "mcp_code_server" and not lazy_mcp:
            argv.append("--eager-mcp")
        if case.get("verify"):
            argv.extend(["--verify", case["verify"]])

        t0 = time.time()
        proc = subprocess.run(argv, capture_output=True, text=True, cwd=workdir, env=env, timeout=300)
        elapsed = round(time.time() - t0, 2)
        events = parse_ndjson_events(proc.stdout)

        usage = analyze_tool_usage(events)
        usage_events = [e for e in events if e.get("type") == "usage_updated"]
        total_prompt_tokens = sum(int(e.get("prompt_tokens", 0)) for e in usage_events)
        total_completion_tokens = sum(int(e.get("completion_tokens", 0)) for e in usage_events)
        completed = any(e.get("type") == "goal_completed" for e in events)
        summaries = [e.get("summary", "") for e in events if e.get("type") == "goal_completed"]
        errors = [e.get("error", "") for e in events if e.get("type") == "error"]
        gt_ok = check_ground_truth(case, workdir, events)

        return {
            "arm": arm,
            "exit_code": proc.returncode,
            "secs": elapsed,
            "llm_calls": len(usage_events),
            "tool_calls": usage["tool_calls"],
            "tools_used": usage["tools_used"],
            "code_intel_calls": usage["code_intel_calls"],
            "code_intel_succeeded": usage["code_intel_succeeded"],
            "mcp_code_calls": usage["mcp_code_calls"],
            "mcp_code_succeeded": usage["mcp_code_succeeded"],
            "scip_indexed": scip_indexed,
            "total_prompt_tokens": total_prompt_tokens,
            "total_completion_tokens": total_completion_tokens,
            "completed": completed,
            "ground_truth_ok": gt_ok,
            "summary": (summaries[-1] if summaries else "")[:500],
            "errors": errors[:3],
        }
    finally:
        shutil.rmtree(workdir, ignore_errors=True)
        shutil.rmtree(home_dir, ignore_errors=True)


def summarize_spread(values):
    if not values:
        return {"median": 0, "min": 0, "max": 0}
    return {
        "median": round(statistics.median(values), 2),
        "min": min(values),
        "max": max(values),
    }


def pct_delta(treatment, baseline):
    if baseline == 0:
        return 0.0
    return round(((treatment - baseline) / baseline) * 100.0, 1)


def arm_did_work_run(arm, trial_or_report, is_spread=False):
    if is_spread:
        h_ok = trial_or_report["code_intel_succeeded_spread"]["median"]
        m_ok = trial_or_report["mcp_code_succeeded_spread"]["median"]
    else:
        h_ok = trial_or_report["code_intel_succeeded"]
        m_ok = trial_or_report["mcp_code_succeeded"]
    if arm == "mcp_code_server":
        return m_ok >= 1
    if arm in ("code_intel", "unprompted"):
        return h_ok >= 1
    return True


def run_mock_suite(harness_bin, cases, arms, report_path, index_scip=False, code_server_bin=None, lazy_mcp=False):
    controller = MockCodeEvalServer()
    server = start_mock_server(controller)
    base_url = f"http://127.0.0.1:{server.server_address[1]}/v1"
    ra = find_scip_rust_analyzer() if index_scip else None
    results = []
    try:
        for case in cases:
            arm_trials = {}
            for arm in arms:
                controller.configure(case["id"], arm)
                arm_trials[arm] = run_trial(
                    harness_bin,
                    case,
                    arm,
                    base_url=base_url,
                    model="mock-model",
                    index_scip=index_scip,
                    rust_analyzer=ra,
                    code_server_bin=code_server_bin,
                    lazy_mcp=lazy_mcp,
                    mock_mode=True,
                )

            arm_checks = {}
            for arm, t in arm_trials.items():
                work_ok = arm_did_work_run(arm, t, is_spread=False)
                arm_checks[arm] = t["ground_truth_ok"] and t["completed"] and work_ok
            passed = all(arm_checks.values())
            bb = arm_trials.get("bash_baseline")
            if bb:
                for arm in ("code_intel", "unprompted", "mcp_code_server"):
                    if arm in arm_trials and arm_trials[arm]["tool_calls"] >= bb["tool_calls"]:
                        passed = False

            entry = {
                "id": case["id"],
                "passed": passed,
                "run_count": 1,
                "limiter": "mock-server (deterministic replay; real harness IPC + MCP + CodeWorkspace)",
                "arm_passed": arm_checks,
                "arms": arm_trials,
            }
            results.append(entry)
            status = "PASS" if passed else "FAIL"
            parts = []
            for arm in arms:
                t = arm_trials[arm]
                if arm == "mcp_code_server":
                    tag = f"mcp={t['mcp_code_succeeded']}/{t['mcp_code_calls']}"
                elif arm in ("code_intel", "unprompted"):
                    tag = f"h.code={t['code_intel_succeeded']}/{t['code_intel_calls']}"
                else:
                    tag = f"tools={t['tool_calls']}"
                parts.append(f"{arm}:{tag}")
            print(f"{status}  {case['id']:28s} " + "  ".join(parts))
    finally:
        server.shutdown()

    report = {
        "mode": "mock-server",
        "arms": list(arms),
        "run_count": 1,
        "all_passed": all(r["passed"] for r in results),
        "results": results,
    }
    Path(report_path).write_text(json.dumps(report, indent=2))
    print(f"\n{sum(r['passed'] for r in results)}/{len(results)} passed")
    return 0 if report["all_passed"] else 1


def run_live_suite(
    harness_bin,
    cases,
    arms,
    runs,
    report_path,
    base_url=None,
    model=None,
    index_scip=False,
    code_server_bin=None,
    lazy_mcp=False,
):
    ra = find_scip_rust_analyzer() if index_scip else None
    summary = []
    all_passed = True
    resolved_model = model or os.environ.get("OPENAI_MODEL") or "default"
    resolved_base_url = base_url or os.environ.get("OPENAI_BASE_URL") or "default"

    for case in cases:
        arm_reports = {}
        for arm in arms:
            trials = [
                run_trial(
                    harness_bin,
                    case,
                    arm,
                    base_url=base_url,
                    model=model,
                    index_scip=index_scip,
                    rust_analyzer=ra,
                    code_server_bin=code_server_bin,
                    lazy_mcp=lazy_mcp,
                    mock_mode=False,
                )
                for _ in range(runs)
            ]
            pass_count = sum(1 for t in trials if t["ground_truth_ok"])
            h_adopted = sum(1 for t in trials if t["code_intel_succeeded"] >= 1)
            m_adopted = sum(1 for t in trials if t["mcp_code_succeeded"] >= 1)
            any_adopted = sum(
                1 for t in trials if (t["code_intel_succeeded"] + t["mcp_code_succeeded"]) >= 1
            )
            arm_reports[arm] = {
                "runs": runs,
                "ground_truth_pass_rate": round(pass_count / runs, 3),
                "h_code_adoption_rate": round(h_adopted / runs, 3),
                "mcp_code_adoption_rate": round(m_adopted / runs, 3),
                "any_code_intel_adoption_rate": round(any_adopted / runs, 3),
                "code_intel_calls_spread": summarize_spread([t["code_intel_calls"] for t in trials]),
                "code_intel_succeeded_spread": summarize_spread([t["code_intel_succeeded"] for t in trials]),
                "mcp_code_calls_spread": summarize_spread([t["mcp_code_calls"] for t in trials]),
                "mcp_code_succeeded_spread": summarize_spread([t["mcp_code_succeeded"] for t in trials]),
                "tool_calls_spread": summarize_spread([t["tool_calls"] for t in trials]),
                "llm_calls_spread": summarize_spread([t["llm_calls"] for t in trials]),
                "total_prompt_tokens_spread": summarize_spread([t["total_prompt_tokens"] for t in trials]),
                "secs_spread": summarize_spread([t["secs"] for t in trials]),
                "tools_used_per_run": [t["tools_used"] for t in trials],
                "summaries": [t["summary"] for t in trials],
                "errors": [e for t in trials for e in t["errors"]][:5],
            }

        arm_passed = {}
        for arm, rep in arm_reports.items():
            if arm == "bash_baseline":
                arm_passed[arm] = rep["ground_truth_pass_rate"] >= 1.0
            else:
                arm_passed[arm] = (
                    rep["ground_truth_pass_rate"] >= 1.0
                    and arm_did_work_run(arm, rep, is_spread=True)
                )

        case_passed = all(arm_passed.values())
        if not case_passed:
            all_passed = False

        deltas = {}
        bb = arm_reports.get("bash_baseline")
        if bb:
            for arm, rep in arm_reports.items():
                if arm == "bash_baseline":
                    continue
                deltas[arm] = {
                    "tool_call_delta_pct": pct_delta(
                        rep["tool_calls_spread"]["median"], bb["tool_calls_spread"]["median"]
                    ),
                    "prompt_token_delta_pct": pct_delta(
                        rep["total_prompt_tokens_spread"]["median"],
                        bb["total_prompt_tokens_spread"]["median"],
                    ),
                }

        entry = {
            "id": case["id"],
            "model": resolved_model,
            "base_url": resolved_base_url,
            "run_count": runs,
            "limiter": f"max_iterations={case.get('max_iterations', 8)}",
            "arm_passed": arm_passed,
            "deltas_vs_bash": deltas,
            "arms": arm_reports,
            "passed": case_passed,
        }
        summary.append(entry)

        parts = []
        for arm in arms:
            rep = arm_reports[arm]
            if arm == "mcp_code_server":
                adopt = f"mcp={rep['mcp_code_adoption_rate']:.0%}"
            elif arm in ("code_intel", "unprompted"):
                adopt = f"h.code={rep['h_code_adoption_rate']:.0%}"
            else:
                adopt = "baseline"
            parts.append(
                f"{arm}(gt={rep['ground_truth_pass_rate']:.0%},{adopt},"
                f"tools={rep['tool_calls_spread']['median']},"
                f"tok={rep['total_prompt_tokens_spread']['median']})"
            )
        print(f"{'PASS' if case_passed else 'FAIL'}  {case['id']:28s} " + " | ".join(parts))

    report = {
        "mode": "live",
        "model": resolved_model,
        "base_url": resolved_base_url,
        "arms": list(arms),
        "runs": runs,
        "all_passed": all_passed,
        "results": summary,
    }
    Path(report_path).write_text(json.dumps(report, indent=2))
    return 0 if all_passed else 1


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--harness", default="harness")
    ap.add_argument("--server", default=None,
                    help="harness-code-server binary (default: sibling of --harness)")
    ap.add_argument("--mock-server", action="store_true")
    ap.add_argument("--index-scip", action="store_true",
                    help="Pre-build index.scip with rust-analyzer for code-intel arms")
    ap.add_argument("--arms", default=",".join(DEFAULT_ARMS),
                    help=f"Comma-separated arms from: {','.join(DEFAULT_ARMS)}")
    ap.add_argument("--lazy-mcp", action="store_true",
                    help="Use lazy tool_search discovery instead of --eager-mcp in mcp_code_server arm")
    ap.add_argument("--model", default=None, help="Explicit --model passed to harness in live mode")
    ap.add_argument("--base-url", default=None, help="Explicit --base-url passed to harness in live mode")
    ap.add_argument("--mlx", action="store_true",
                    help="Shorthand for --base-url http://localhost:8000/v1")
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--report", default=str(HERE / "report.json"))
    args = ap.parse_args()

    harness_bin = Path(args.harness).resolve()
    arms = [a.strip() for a in args.arms.split(",") if a.strip()]
    unknown = [a for a in arms if a not in DEFAULT_ARMS]
    if unknown:
        print(f"ERROR: unknown arms: {unknown} (expected subset of {list(DEFAULT_ARMS)})", file=sys.stderr)
        sys.exit(2)

    code_server_bin = resolve_code_server(harness_bin, args.server)
    if "mcp_code_server" in arms and not code_server_bin:
        print("ERROR: mcp_code_server arm requires harness-code-server binary (pass --server)", file=sys.stderr)
        sys.exit(2)

    base_url = args.base_url or ("http://localhost:8000/v1" if args.mlx else None)
    cases = [json.loads(l) for l in (HERE / "cases.jsonl").read_text().splitlines() if l.strip()]

    if args.mock_server:
        sys.exit(run_mock_suite(
            harness_bin, cases, arms, args.report,
            index_scip=args.index_scip,
            code_server_bin=code_server_bin,
            lazy_mcp=args.lazy_mcp,
        ))
    sys.exit(run_live_suite(
        harness_bin, cases, arms, args.runs, args.report,
        base_url=base_url,
        model=args.model,
        index_scip=args.index_scip,
        code_server_bin=code_server_bin,
        lazy_mcp=args.lazy_mcp,
    ))


if __name__ == "__main__":
    sys.exit(main())
