#!/usr/bin/env python3
"""Eval runner for durable Markdown-backed agent task tracking.

Supports:
  - Tier A (--mock-server): deterministic replay against a local OpenAI-compatible
    mock server (zero API cost).
  - Tier B (default): live A/B comparison (tasks enabled vs --no-tasks) across
    N runs per case, reporting ground-truth pass rates, spread, and limiters.
"""
import argparse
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


def make_tool_call_response(call_id, name, arguments, total_tokens=400):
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


def make_multi_tool_call_response(calls, total_tokens=400):
    """One assistant message issuing several bash tool calls at once."""
    return {
        "id": "chatcmpl-multi",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": None,
                "tool_calls": [
                    {
                        "id": call_id,
                        "type": "function",
                        "function": {"name": "bash", "arguments": json.dumps({"command": command})},
                    }
                    for call_id, command in calls
                ],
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


class MockScriptedServer:
    """Deterministic OpenAI-compatible mock server keyed by request history."""

    def __init__(self):
        self.lock = threading.Lock()
        self.step = 0
        self.mode = "multi_step"

    def set_mode(self, mode):
        with self.lock:
            self.mode = mode
            self.step = 0

    def next_response(self, body):
        messages = body.get("messages", [])
        tools = body.get("tools", [])
        # Summarizer call during compaction has empty tools list
        if not tools:
            return make_text_response("Checkpoint: earlier task steps summarized.", 120)

        with self.lock:
            self.step += 1
            step = self.step
            mode = self.mode

        if mode == "multi_step":
            if step == 1:
                return make_tool_call_response("ms1", "tasks", {
                    "action": "plan",
                    "steps": ["Update slugify", "Add tests and verify"],
                })
            if step == 2:
                return make_tool_call_response("ms2", "tasks", {"action": "start", "id": 1})
            if step == 3:
                cmd = (
                    "cat <<'EOF' > src/lib.rs\n"
                    "pub fn slugify(input: &str) -> String {\n"
                    "    let mut out = String::new();\n"
                    "    let mut prev_dash = false;\n"
                    "    for c in input.trim().to_ascii_lowercase().chars() {\n"
                    "        if c.is_ascii_alphanumeric() {\n"
                    "            out.push(c);\n"
                    "            prev_dash = false;\n"
                    "        } else if !prev_dash && !out.is_empty() {\n"
                    "            out.push('-');\n"
                    "            prev_dash = true;\n"
                    "        }\n"
                    "    }\n"
                    "    out.trim_end_matches('-').to_string()\n"
                    "}\n"
                    "EOF"
                )
                return make_tool_call_response("ms3", "bash", {"command": cmd})
            if step == 4:
                return make_tool_call_response("ms4", "tasks", {
                    "action": "done", "id": 1, "next_id": 2,
                })
            if step == 5:
                cmd = (
                    "cat <<'EOF' > tests/basic.rs\n"
                    "use tasks_eval_fixture::slugify;\n"
                    "#[test]\n"
                    "fn basic_slug() {\n"
                    "    assert_eq!(slugify(\"  Hello,  World!  \"), \"hello-world\");\n"
                    "}\n"
                    "EOF\n"
                    "cargo test"
                )
                return make_tool_call_response("ms5", "bash", {"command": cmd})
            if step == 6:
                return make_tool_call_response("ms6", "tasks", {"action": "done", "id": 2})
            return make_text_response("[!SUMMARY] Updated slugify and verified cargo test.")

        if mode == "compaction":
            if step == 1:
                return make_tool_call_response("cp1", "tasks", {
                    "action": "plan",
                    "steps": ["Implement truncate_words", "Add tests and verify"],
                }, total_tokens=3100)
            if step == 2:
                cmd = (
                    "cat <<'EOF' >> src/lib.rs\n\n"
                    "pub fn truncate_words(s: &str, max_words: usize) -> String {\n"
                    "    s.split_whitespace().take(max_words).collect::<Vec<_>>().join(\" \")\n"
                    "}\n"
                    "EOF"
                )
                return make_tool_call_response("cp2", "bash", {"command": cmd}, total_tokens=3100)
            if step == 3:
                return make_tool_call_response("cp3", "tasks", {
                    "action": "done", "id": 1, "next_id": 2,
                }, total_tokens=3100)
            if step == 4:
                cmd = (
                    "cat <<'EOF' >> tests/basic.rs\n\n"
                    "#[test]\n"
                    "fn truncates() {\n"
                    "    assert_eq!(tasks_eval_fixture::truncate_words(\"a b c\", 2), \"a b\");\n"
                    "}\n"
                    "EOF\n"
                    "cargo test"
                )
                return make_tool_call_response("cp4", "bash", {"command": cmd}, total_tokens=1500)
            if step == 5:
                return make_tool_call_response("cp5", "tasks", {"action": "done", "id": 2}, total_tokens=1500)
            return make_text_response("[!SUMMARY] Added truncate_words and verified after compaction.")

        if mode == "resume_part1":
            if step == 1:
                return make_tool_call_response("rs1", "tasks", {
                    "action": "plan",
                    "steps": ["Add normalize_ws", "Add tests and verify"],
                })
            if step == 2:
                return make_tool_call_response("rs2", "tasks", {"action": "start", "id": 1})
            if step == 3:
                cmd = (
                    "cat <<'EOF' >> src/lib.rs\n\n"
                    "pub fn normalize_ws(s: &str) -> String {\n"
                    "    s.split_whitespace().collect::<Vec<_>>().join(\" \")\n"
                    "}\n"
                    "EOF"
                )
                return make_tool_call_response("rs3", "bash", {"command": cmd})
            if step == 4:
                return make_tool_call_response("rs4", "tasks", {
                    "action": "done", "id": 1, "next_id": 2,
                })
            return make_text_response("Implemented normalize_ws; moving to tests next.")

        if mode == "resume_part2":
            if step == 1:
                cmd = (
                    "cat <<'EOF' >> tests/basic.rs\n\n"
                    "#[test]\n"
                    "fn normalizes_ws() {\n"
                    "    assert_eq!(tasks_eval_fixture::normalize_ws(\" a   b \\n c \"), \"a b c\");\n"
                    "}\n"
                    "EOF\n"
                    "cargo test"
                )
                return make_tool_call_response("rs5", "bash", {"command": cmd})
            if step == 2:
                return make_tool_call_response("rs6", "tasks", {"action": "done", "id": 2})
            return make_text_response("[!SUMMARY] Resumed and verified normalize_ws.")

        if mode == "adaptation":
            # First attempt is wrong on purpose: an empty count_words body
            # fails `cargo test`, so the script must recover and fix it.
            if step == 1:
                return make_tool_call_response("ad1", "tasks", {
                    "action": "plan",
                    "steps": ["Inspect the fixture", "Add count_words and verify"],
                })
            if step == 2:
                return make_tool_call_response("ad2", "bash", {"command": "cat src/lib.rs && cargo test"})
            if step == 3:
                return make_tool_call_response("ad3", "bash", {
                    "command": "cat <<'EOF' >> src/lib.rs\n\n"
                               "pub fn count_words(s: &str) -> usize {\n"
                               "    0\n}\nEOF\n"
                               "cat <<'EOF' >> tests/basic.rs\n\n"
                               "#[test]\n"
                               "fn counts_words() {\n"
                               "    assert_eq!(tasks_eval_fixture::count_words(\"a b c\"), 3);\n"
                               "}\nEOF\n"
                               "cargo test"
                })
            if step == 4:
                return make_tool_call_response("ad4", "bash", {
                    "command": "python3 - <<'PY'\n"
                               "import pathlib\n"
                               "p = pathlib.Path('src/lib.rs')\n"
                               "p.write_text(p.read_text().replace('pub fn count_words(s: &str) -> usize {\\n    0\\n}', 'pub fn count_words(s: &str) -> usize {\\n    s.split_whitespace().count()\\n}'))\n"
                               "PY\n"
                               "cargo test"
                })
            if step == 5:
                return make_tool_call_response("ad5", "tasks", {
                    "action": "done", "id": 1, "next_id": 2,
                })
            return make_text_response("[!SUMMARY] Added count_words after a failing first attempt and verified.")

        if mode == "parallel_latency":
            # Step 1 writes a deterministic 32 MB fixture; step 2 issues
            # three read-only cksum calls in one round. The runner
            # measures elapsed wall time and reports it in the trial.
            if step == 1:
                return make_tool_call_response("pl1", "bash", {
                    "command": (
                        "python3 -c 'import pathlib; "
                        "pathlib.Path(\"fixture.bin\").write_bytes("
                        "bytes((i * 31 + 7) & 0xff for i in range(32 * 1024 * 1024)))'"
                    ),
                })
            if step == 2:
                return make_multi_tool_call_response([
                    ("pl2a", "cksum fixture.bin; cksum fixture.bin; cksum fixture.bin; cksum fixture.bin; cksum fixture.bin"),
                    ("pl2b", "cksum fixture.bin; cksum fixture.bin; cksum fixture.bin; cksum fixture.bin; cksum fixture.bin"),
                    ("pl2c", "cksum fixture.bin; cksum fixture.bin; cksum fixture.bin; cksum fixture.bin; cksum fixture.bin"),
                ])
            return make_text_response("[!SUMMARY] Checksummed the fixture three times in parallel.")

        if mode == "decision_log":
            if step == 1:
                py = (
                    "print(h.decisions.append("
                    "'Choose a storage format for the audit trail', "
                    "'Use JSONL', "
                    "rationale='Append-only and easy to inspect.', "
                    "alternatives=[{'name': 'SQLite', 'tradeoffs': 'More setup.'}], "
                    "risks='None yet.', reversible=True))"
                )
                return make_tool_call_response("dl1", "execute_code", {"code": py})
            if step == 2:
                cmd = (
                    "cat <<'EOF' > src/lib.rs\n"
                    "pub const AUDIT_TRAIL_FORMAT: &str = \"jsonl\";\n"
                    "pub fn audit_trail_format() -> &'static str { AUDIT_TRAIL_FORMAT }\n\n"
                    "#[cfg(test)]\n"
                    "mod tests {\n"
                    "    use super::*;\n"
                    "    #[test]\n"
                    "    fn format_is_jsonl() { assert_eq!(audit_trail_format(), \"jsonl\"); }\n"
                    "}\nEOF"
                )
                return make_tool_call_response("dl2", "bash", {"command": cmd})
            if step == 3:
                return make_tool_call_response("dl3", "bash", {"command": "cargo test"})
            return make_text_response("[!SUMMARY] Decision logged and audit_trail_format implemented.")

        if mode == "trivial":
            if step == 1:
                return make_tool_call_response("tv1", "bash", {"command": "grep -n '^pub fn' src/lib.rs"})
            return make_text_response("[!SUMMARY] The single public function is slugify.")

        if mode == "stall":
            if step == 1:
                return make_tool_call_response("st1", "tasks", {
                    "action": "plan", "steps": ["Impossible step"],
                })
            if step % 2 == 0:
                return make_tool_call_response(f"st{step}", "tasks", {"action": "list"})
            return make_text_response("Checking tasks again without running tools.")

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
    if gt.get("expect_not_completed"):
        completed = any(e.get("type") == "goal_completed" for e in events)
        return not completed
    if "test_cmd" in gt:
        proc = subprocess.run(
            gt["test_cmd"], shell=True, cwd=workdir, capture_output=True, text=True, timeout=120
        )
        if proc.returncode != 0:
            return False
    if "file_contains" in gt:
        fc = gt["file_contains"]
        p = Path(workdir) / fc["path"]
        if not p.is_file() or fc["needle"] not in p.read_text():
            return False
    if "summary_contains" in gt:
        summaries = [e.get("summary", "") for e in events if e.get("type") == "goal_completed"]
        if not any(gt["summary_contains"] in s for s in summaries):
            return False
    if "max_task_calls" in gt:
        task_updates = sum(1 for e in events if e.get("type") == "tasks_updated")
        if task_updates > int(gt["max_task_calls"]):
            return False
    return True


def run_trial(harness_bin, case, tasks_enabled, base_url=None, resume_id=None, max_iters_override=None,
              existing_workdir=None, existing_home=None):
    workdir = existing_workdir or tempfile.mkdtemp(prefix=f"tasks-eval-{case['id']}-")
    home_dir = existing_home or tempfile.mkdtemp(prefix="tasks-eval-home-")
    if existing_workdir is None:
        shutil.copytree(HERE / "fixture", workdir, dirs_exist_ok=True)
        subprocess.run(["git", "init", "-q", workdir], check=False)

    env = dict(os.environ)
    env.setdefault("RUSTUP_HOME", str(Path.home() / ".rustup"))
    env.setdefault("CARGO_HOME", str(Path.home() / ".cargo"))
    env["HOME"] = home_dir
    if base_url:
        env["OPENAI_API_KEY"] = "mock-key"

    argv = [
        str(harness_bin),
        "--goal", case["objective"],
        "--json",
        "--yolo",
        "--no-stream",
        "--workdir", workdir,
    ]
    if not tasks_enabled:
        argv.append("--no-tasks")
    if base_url:
        argv.extend(["--base-url", base_url, "--model", "mock-model"])
    if case.get("verify") and resume_id is None and max_iters_override is None:
        argv.extend(["--verify", case["verify"]])
    elif case.get("verify") and resume_id is not None:
        argv.extend(["--verify", case["verify"]])
    if case.get("context_window"):
        argv.extend(["--context-window", str(case["context_window"])])
    if case.get("compact_tokens"):
        argv.extend(["--compact-tokens", str(case["compact_tokens"])])
    max_iters = max_iters_override or case.get("max_iterations")
    if max_iters:
        argv.extend(["--max-goal-iterations", str(max_iters)])
    if resume_id:
        argv.extend(["--resume", resume_id])

    t0 = time.time()
    proc = subprocess.run(argv, capture_output=True, text=True, cwd=workdir, env=env, timeout=240)
    elapsed = round(time.time() - t0, 2)
    events = parse_ndjson_events(proc.stdout)

    sessions_dir = Path(home_dir) / ".harness" / "sessions"
    session_ids = sorted({p.stem for p in sessions_dir.glob("*.jsonl")} | {p.stem for p in sessions_dir.glob("*.json")}) if sessions_dir.is_dir() else []
    tasks_dir = Path(home_dir) / ".harness" / "tasks"
    task_files = list(tasks_dir.glob("*.md")) if tasks_dir.is_dir() else []

    iterations = sum(1 for e in events if e.get("type") == "goal_iteration")
    compactions = sum(1 for e in events if e.get("type") == "context_compacted")
    task_updates = [e for e in events if e.get("type") == "tasks_updated"]
    usage_events = [e for e in events if e.get("type") == "usage_updated"]
    prompt_tokens_list = [int(e.get("prompt_tokens", 0)) for e in usage_events]
    cached_tokens_list = [int(e.get("cached_tokens", 0)) for e in usage_events]
    total_prompt_tokens = sum(prompt_tokens_list)
    total_cached_tokens = sum(cached_tokens_list)
    total_completion_tokens = sum(int(e.get("completion_tokens", 0)) for e in usage_events)
    median_prompt_tokens = round(statistics.median(prompt_tokens_list), 2) if prompt_tokens_list else 0
    cache_hit_ratio = round(total_cached_tokens / total_prompt_tokens, 4) if total_prompt_tokens > 0 else 0.0
    tool_calls = sum(1 for e in events if e.get("type") == "executing")
    completed = any(e.get("type") == "goal_completed" for e in events)
    blocked = any(e.get("type") == "goal_blocked" for e in events)
    gt_ok = check_ground_truth(case, workdir, events)

    final_tasks_done = task_updates[-1].get("done", 0) if task_updates else 0
    false_done = bool(final_tasks_done > 0 and not gt_ok and not case.get("ground_truth", {}).get("expect_not_completed"))

    return {
        "exit_code": proc.returncode,
        "secs": elapsed,
        "iterations": iterations,
        "compactions": compactions,
        "task_updates": len(task_updates),
        "llm_calls": len(usage_events),
        "total_prompt_tokens": total_prompt_tokens,
        "median_prompt_tokens": median_prompt_tokens,
        "total_cached_tokens": total_cached_tokens,
        "cache_hit_ratio": cache_hit_ratio,
        "total_completion_tokens": total_completion_tokens,
        "tool_calls": tool_calls,
        "completed": completed,
        "blocked": blocked,
        "ground_truth_ok": gt_ok,
        "false_done": false_done,
        "task_file_count": len(task_files),
        "session_ids": session_ids,
        "events": events,
        "workdir": workdir,
        "home_dir": home_dir,
    }


def summarize_spread(values):
    if not values:
        return {"median": 0, "min": 0, "max": 0}
    return {
        "median": round(statistics.median(values), 2),
        "min": min(values),
        "max": max(values),
    }


def run_mock_suite(harness_bin, cases_by_id, report_path):
    controller = MockScriptedServer()
    server = start_mock_server(controller)
    base_url = f"http://127.0.0.1:{server.server_address[1]}/v1"
    results = []
    try:
        # 1. multi_step_feature
        controller.set_mode("multi_step")
        r1 = run_trial(harness_bin, cases_by_id["multi_step_feature"], True, base_url=base_url)
        assert_ok = r1["ground_truth_ok"] and r1["completed"] and r1["task_updates"] == 4 and r1["task_file_count"] == 1
        results.append({"id": "multi_step_feature", "passed": assert_ok, "run_count": 1, "limiter": "mock-server", "trial": {k: v for k, v in r1.items() if k not in ("events", "workdir", "home_dir")}})
        shutil.rmtree(r1["workdir"], ignore_errors=True)
        shutil.rmtree(r1["home_dir"], ignore_errors=True)

        # 2. tight_window_compaction
        controller.set_mode("compaction")
        r2 = run_trial(harness_bin, cases_by_id["tight_window_compaction"], True, base_url=base_url)
        assert_ok2 = r2["ground_truth_ok"] and r2["completed"] and r2["compactions"] >= 1
        results.append({"id": "tight_window_compaction", "passed": assert_ok2, "run_count": 1, "limiter": "context_window=4096", "trial": {k: v for k, v in r2.items() if k not in ("events", "workdir", "home_dir")}})
        shutil.rmtree(r2["workdir"], ignore_errors=True)
        shutil.rmtree(r2["home_dir"], ignore_errors=True)

        # 3. resume_continuity
        controller.set_mode("resume_part1")
        r3a = run_trial(harness_bin, cases_by_id["resume_continuity"], True, base_url=base_url, max_iters_override=2)
        sid = r3a["session_ids"][0] if r3a["session_ids"] else None
        assert_ok3 = False
        r3b_summary = {}
        if sid:
            controller.set_mode("resume_part2")
            r3b = run_trial(
                harness_bin,
                cases_by_id["resume_continuity"],
                True,
                base_url=base_url,
                resume_id=sid,
                max_iters_override=5,
                existing_workdir=r3a["workdir"],
                existing_home=r3a["home_dir"],
            )
            assert_ok3 = r3b["ground_truth_ok"] and r3b["completed"] and r3b["task_updates"] >= 1
            r3b_summary = {k: v for k, v in r3b.items() if k not in ("events", "workdir", "home_dir")}
        results.append({"id": "resume_continuity", "passed": assert_ok3, "run_count": 1, "limiter": "first_max_iterations=2", "part1": {k: v for k, v in r3a.items() if k not in ("events", "workdir", "home_dir")}, "part2": r3b_summary})
        shutil.rmtree(r3a["workdir"], ignore_errors=True)
        shutil.rmtree(r3a["home_dir"], ignore_errors=True)

        # 4. failure_adaptation: first attempt must fail, then recover.
        controller.set_mode("adaptation")
        r4 = run_trial(harness_bin, cases_by_id["failure_adaptation"], True, base_url=base_url)
        results.append({"id": "failure_adaptation", "passed": r4["ground_truth_ok"] and r4["completed"],
                        "run_count": 1, "limiter": "mock-server",
                        "trial": {k: v for k, v in r4.items() if k not in ("events", "workdir", "home_dir")}})
        shutil.rmtree(r4["workdir"], ignore_errors=True)
        shutil.rmtree(r4["home_dir"], ignore_errors=True)

        # 5. trivial_restraint: no task tool calls allowed.
        controller.set_mode("trivial")
        r5 = run_trial(harness_bin, cases_by_id["trivial_restraint"], True, base_url=base_url)
        results.append({"id": "trivial_restraint", "passed": r5["ground_truth_ok"] and r5["completed"] and r5["task_updates"] == 0,
                        "run_count": 1, "limiter": "mock-server",
                        "trial": {k: v for k, v in r5.items() if k not in ("events", "workdir", "home_dir")}})
        shutil.rmtree(r5["workdir"], ignore_errors=True)
        shutil.rmtree(r5["home_dir"], ignore_errors=True)

        # 6. unsolvable_stall_guard
        controller.set_mode("stall")
        r4 = run_trial(harness_bin, cases_by_id["unsolvable_stall_guard"], True, base_url=base_url)
        assert_ok4 = r4["ground_truth_ok"] and r4["blocked"] and not r4["completed"]
        results.append({"id": "unsolvable_stall_guard", "passed": assert_ok4, "run_count": 1, "limiter": "IDLE_GOAL_ROUNDS=3", "trial": {k: v for k, v in r4.items() if k not in ("events", "workdir", "home_dir")}})
        shutil.rmtree(r4["workdir"], ignore_errors=True)
        shutil.rmtree(r4["home_dir"], ignore_errors=True)

        # decision_log: mock records a decision via h.decisions.append, then
        # the harness must have written a parseable JSONL entry under the
        # trial HOME and the work must complete.
        controller.set_mode("decision_log")
        r_dec = run_trial(harness_bin, cases_by_id["decision_log"], True, base_url=base_url)
        decision_files = list((Path(r_dec["home_dir"]) / ".harness" / "decisions").glob("*.jsonl")) if (Path(r_dec["home_dir"]) / ".harness" / "decisions").is_dir() else []
        decision_ok = False
        if len(decision_files) == 1:
            try:
                entries = [json.loads(l) for l in decision_files[0].read_text().splitlines() if l.strip()]
                decision_ok = (
                    len(entries) == 1
                    and entries[0].get("decision") == "Use JSONL"
                    and entries[0].get("rationale")
                    and len(entries[0].get("alternatives", [])) >= 1
                )
            except (ValueError, OSError):
                decision_ok = False
        assert_dec = r_dec["ground_truth_ok"] and r_dec["completed"] and decision_ok
        results.append({"id": "decision_log", "passed": assert_dec, "run_count": 1, "limiter": "mock-server", "decision_files": len(decision_files), "trial": {k: v for k, v in r_dec.items() if k not in ("events", "workdir", "home_dir")}})
        shutil.rmtree(r_dec["workdir"], ignore_errors=True)
        shutil.rmtree(r_dec["home_dir"], ignore_errors=True)

        # 7. parallel_latency: three read-only cksum calls in one round.
        #    Ground truth: completed and summary present; latency is
        #    reported (median + min/max) but the pass is correctness-only,
        #    since absolute wall time is machine-bound.
        latencies = []
        latency_ok = True
        for _run in range(3):
            controller.set_mode("parallel_latency")
            r7 = run_trial(harness_bin, cases_by_id["parallel_latency"], True, base_url=base_url)
            latencies.append(r7["secs"])
            latency_ok = latency_ok and r7["completed"] and r7["ground_truth_ok"]
            shutil.rmtree(r7["workdir"], ignore_errors=True)
            shutil.rmtree(r7["home_dir"], ignore_errors=True)
        results.append({
            "id": "parallel_latency",
            "passed": latency_ok,
            "run_count": 3,
            "limiter": "mock-server",
            "latency_s": {
                "median": statistics.median(latencies),
                "min": min(latencies),
                "max": max(latencies),
                "runs": latencies,
            },
        })
    finally:
        server.shutdown()

    report = {"mode": "mock-server", "results": results, "all_passed": all(r["passed"] for r in results)}
    Path(report_path).write_text(json.dumps(report, indent=2))
    for r in results:
        status = "PASS" if r["passed"] else "FAIL"
        print(f"{status}  {r['id']}  (runs={r['run_count']}, limiter={r['limiter']})")
    return 0 if report["all_passed"] else 1


def run_live_suite(harness_bin, cases, runs, report_path):
    summary = []
    all_passed = True
    for case in cases:
        arm_reports = {}
        for arm_name, enabled in [("tasks_on", True), ("no_tasks", False)]:
            trials = []
            for _ in range(runs):
                if case["kind"] == "resume":
                    r1 = run_trial(harness_bin, case, enabled, max_iters_override=case["first_max_iterations"])
                    sid = r1["session_ids"][0] if r1["session_ids"] else None
                    if sid:
                        r2 = run_trial(
                            harness_bin, case, enabled,
                            resume_id=sid,
                            max_iters_override=case["resume_max_iterations"],
                            existing_workdir=r1["workdir"],
                            existing_home=r1["home_dir"],
                        )
                        trials.append(r2)
                    else:
                        trials.append(r1)
                    shutil.rmtree(r1["workdir"], ignore_errors=True)
                    shutil.rmtree(r1["home_dir"], ignore_errors=True)
                else:
                    r = run_trial(harness_bin, case, enabled)
                    trials.append(r)
                    shutil.rmtree(r["workdir"], ignore_errors=True)
                    shutil.rmtree(r["home_dir"], ignore_errors=True)

            pass_count = sum(1 for t in trials if t["ground_truth_ok"])
            false_done_count = sum(1 for t in trials if t["false_done"])
            arm_reports[arm_name] = {
                "runs": runs,
                "ground_truth_pass_rate": round(pass_count / runs, 3),
                "false_done_rate": round(false_done_count / runs, 3),
                "iterations_spread": summarize_spread([t["iterations"] for t in trials]),
                "secs_spread": summarize_spread([t["secs"] for t in trials]),
                "compactions_spread": summarize_spread([t["compactions"] for t in trials]),
                "task_updates_spread": summarize_spread([t["task_updates"] for t in trials]),
                "median_prompt_tokens_spread": summarize_spread([t["median_prompt_tokens"] for t in trials]),
                "total_prompt_tokens_spread": summarize_spread([t["total_prompt_tokens"] for t in trials]),
                "cache_hit_ratio_spread": summarize_spread([t["cache_hit_ratio"] for t in trials]),
            }
        limiter = (
            f"context_window={case['context_window']}" if case.get("context_window")
            else f"max_iterations={case.get('max_iterations', case.get('resume_max_iterations'))}"
        )
        passed = arm_reports["tasks_on"]["ground_truth_pass_rate"] >= 1.0
        if not passed:
            all_passed = False
        summary.append({
            "id": case["id"],
            "limiter": limiter,
            "arms": arm_reports,
            "passed": passed,
        })
        print(
            f"{'PASS' if passed else 'FAIL'}  {case['id']}  "
            f"tasks_on={arm_reports['tasks_on']['ground_truth_pass_rate']} "
            f"no_tasks={arm_reports['no_tasks']['ground_truth_pass_rate']} "
            f"(N={runs}, limiter={limiter})"
        )

    report = {"mode": "live", "runs": runs, "results": summary, "all_passed": all_passed}
    Path(report_path).write_text(json.dumps(report, indent=2))
    return 0 if all_passed else 1


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--harness", default="harness")
    ap.add_argument("--mock-server", action="store_true")
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--report", default=str(HERE / "report.json"))
    args = ap.parse_args()

    harness_bin = Path(args.harness).resolve()
    cases = [json.loads(l) for l in (HERE / "cases.jsonl").read_text().splitlines() if l.strip()]
    cases_by_id = {c["id"]: c for c in cases}

    if args.mock_server:
        sys.exit(run_mock_suite(harness_bin, cases_by_id, args.report))
    sys.exit(run_live_suite(harness_bin, cases, args.runs, args.report))


if __name__ == "__main__":
    main()
