#!/usr/bin/env python3
"""Eval runner for the harness-code SCIP tier (stdio MCP server).

Builds a temp workspace from fixture/, indexes it with rust-analyzer's
`scip` subcommand, then speaks MCP (JSON-RPC over stdio) to
`harness-code-server` and scores symbol/line/kind/provenance expectations.
The `harness code` CLI was removed in Phase 5; this eval exercises the
same CodeWorkspace code through the server the agent actually uses.

Exit 1 if any case fails; exit 0 (SKIP) when no suitable rust-analyzer
or code-server binary is available.
"""
import argparse
import glob
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).parent

PROVENANCE_ALIASES = {"syntaxonly": "syntax-only", "scipstale": "scip, stale"}


def find_scip_rust_analyzer():
    """Return a rust-analyzer binary whose `scip` subcommand works, else None."""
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
            proc = subprocess.run(
                [cand, "scip", "--help"], capture_output=True, timeout=30)
            if proc.returncode == 0:
                return cand
        except Exception:
            continue
    return None


def resolve_server(args):
    """Return a runnable harness-code-server path, or None to skip."""
    if args.server:
        return str(Path(args.server).resolve())
    if args.harness and Path(args.harness).exists():
        candidate = Path(args.harness).parent / "harness-code-server"
        if candidate.exists():
            return str(candidate)
    found = shutil.which("harness-code-server")
    if found:
        return found
    return None


class McpClient:
    """Minimal JSON-RPC client over the server's stdio pipes."""

    def __init__(self, server, workdir, env, timeout=120):
        self.timeout = timeout
        self.proc = subprocess.Popen(
            [server], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True, env=env)
        self._next_id = 0
        self._send({"jsonrpc": "2.0", "id": self._next_id, "method": "initialize",
                    "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                               "clientInfo": {"name": "scip-eval", "version": "1"}}})
        self._recv()
        self._send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        self._next_id += 1

    def _send(self, msg):
        self.proc.stdin.write(json.dumps(msg) + "\n")
        self.proc.stdin.flush()

    def _recv(self):
        line = self.proc.stdout.readline()
        if not line:
            raise RuntimeError(f"code server exited: {self.proc.stderr.read()[:500]}")
        return json.loads(line)

    def call(self, name, arguments):
        t0 = time.time()
        self._send({"jsonrpc": "2.0", "id": self._next_id, "method": "tools/call",
                    "params": {"name": name, "arguments": arguments}})
        self._next_id += 1
        resp = self._recv()
        if "error" in resp:
            return {"exit": 1, "data": {}, "error": str(resp["error"])[:500],
                    "secs": round(time.time() - t0, 2)}
        result = resp.get("result", {})
        if result.get("isError"):
            text = result.get("content", [{}])[0].get("text", "")
            return {"exit": 1, "data": {}, "error": text[:500],
                    "secs": round(time.time() - t0, 2)}
        try:
            data = json.loads(result["content"][0]["text"])
        except (KeyError, IndexError, ValueError):
            data = {"raw": json.dumps(result)[:2000]}
        return {"exit": 0, "data": data, "secs": round(time.time() - t0, 2)}

    def close(self):
        try:
            self.proc.stdin.close()
            self.proc.wait(timeout=10)
        except Exception:
            self.proc.kill()


def collect_strings(node):
    out = []
    if isinstance(node, dict):
        for v in node.values():
            out += collect_strings(v)
    elif isinstance(node, list):
        for v in node:
            out += collect_strings(v)
    elif isinstance(node, str):
        out.append(node)
    return out


def collect_provenances(node):
    out = set()
    if isinstance(node, dict):
        for key, val in node.items():
            if key == "provenance" and isinstance(val, str):
                out.add(PROVENANCE_ALIASES.get(val.lower(), val))
            else:
                out |= collect_provenances(val)
    elif isinstance(node, list):
        for val in node:
            out |= collect_provenances(val)
    return out


def aggregate_provenance(node):
    provs = collect_provenances(node)
    if not provs:
        return None
    for pref in ("scip, stale", "scip", "syntax-only"):
        if pref in provs:
            return pref
    return "/".join(sorted(provs))


def check_provenance(want, got):
    if want == "any":
        return True
    if want == "none":
        return got is None
    if got is None:
        return False
    if want == "scip":
        return got == "scip"
    return got == want


def find_span(node, name=None):
    """Yield (start_line, end_line) spans, optionally for items named `name`."""
    if isinstance(node, dict):
        span = node.get("span")
        if isinstance(span, dict) and isinstance(span.get("start_line"), int):
            if name is None or node.get("name") == name or node.get("qualified_name") == name:
                yield (span["start_line"], span.get("end_line", span["start_line"]))
        for v in node.values():
            yield from find_span(v, name)
    elif isinstance(node, list):
        for v in node:
            yield from find_span(v, name)


def check_expect(expect, data, error_text=""):
    kind = expect.get("kind")
    if kind == "all_of":
        return all(check_expect(sub, data, error_text) for sub in expect.get("items", []))
    if kind == "error_contains":
        return expect["value"].lower() in (error_text or "").lower()
    if kind == "symbol_contains":
        return any(expect["value"] in s for s in collect_strings(data))
    if kind == "name_equals":
        return any(isinstance(n, dict) and n.get("name") == expect["value"]
                   for n in _walk(data))
    if kind == "kind_equals":
        return any(isinstance(n, dict) and n.get("kind") == expect["value"]
                   and (not expect.get("name") or n.get("name") == expect["name"])
                   for n in _walk(data))
    if kind == "line_span":
        spans = list(find_span(data, expect.get("name")))
        return any(s == expect["start"] and e == expect["end"] for s, e in spans)
    if kind == "line_contains":
        return any(isinstance(n, dict) and n.get("line") == expect["value"]
                   for n in _walk(data))
    if kind == "count_gte":
        return _max_list_len(data) >= int(expect["value"])
    if kind == "list_len_eq":
        lst = data.get(expect["field"]) if isinstance(data, dict) else None
        return isinstance(lst, list) and len(lst) == int(expect["value"])
    if kind == "first_field_equals":
        lst = data.get(expect["list"]) if isinstance(data, dict) else None
        return (isinstance(lst, list) and len(lst) > 0 and isinstance(lst[0], dict)
                and lst[0].get(expect["field"]) == expect["value"])
    if kind == "field_equals":
        return any(isinstance(n, dict) and n.get(expect["field"]) == expect["value"]
                   for n in _walk(data))
    if kind == "no_stale":
        return not any(isinstance(n, dict) and n.get("stale") is True for n in _walk(data))
    return False


def _walk(node):
    if isinstance(node, dict):
        yield node
        for v in node.values():
            yield from _walk(v)
    elif isinstance(node, list):
        for v in node:
            yield from _walk(v)


def _max_list_len(node):
    if isinstance(node, list):
        return max([len(node)] + [_max_list_len(v) for v in node], default=0)
    if isinstance(node, dict):
        return max((_max_list_len(v) for v in node.values()), default=0)
    return 0


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--harness", default="harness")
    ap.add_argument("--server", default=None,
                    help="harness-code-server binary (default: sibling of --harness)")
    ap.add_argument("--index-timeout", type=int, default=300)
    ap.add_argument("--report", default=str(HERE / "report.json"))
    ap.add_argument("--keep-workdir", action="store_true")
    args = ap.parse_args()

    server = resolve_server(args)
    if not server:
        print("SKIP: harness-code-server binary not found.")
        print("Build it: cargo build --release --bin harness-code-server")
        return 0
    ra = find_scip_rust_analyzer()
    if ra is None:
        print("SKIP: no rust-analyzer with a working `scip` subcommand.")
        print("Install: rustup toolchain install 1.90.0 -c rust-analyzer")
        print("Or set RUST_ANALYZER=/path/to/rust-analyzer")
        return 0

    workdir = tempfile.mkdtemp(prefix="scip-eval-")
    home = tempfile.mkdtemp(prefix="scip-eval-home-")
    client = None
    try:
        shutil.copytree(HERE / "fixture", workdir, dirs_exist_ok=True)
        subprocess.run(["git", "init", "-q", workdir], check=False)
        env = dict(os.environ)
        env["HOME"] = home
        env["HARNESS_WORKDIR"] = workdir
        # The fixture has no rust-toolchain pin; cargo/rustc/rust-analyzer
        # shims fail without a default toolchain. Point rustup at the
        # toolchain that provided the rust-analyzer binary.
        toolchain = Path(ra).resolve().parent.parent.name
        env.setdefault("RUSTUP_TOOLCHAIN", toolchain)

        # Index into the workdir root; discover_index_files scans it.
        out = Path(workdir) / "index.scip"
        idx = subprocess.run([ra, "scip", workdir, "--output", str(out)],
                            capture_output=True, text=True, timeout=args.index_timeout,
                            env=env)
        if idx.returncode != 0 or not out.exists():
            print(f"FATAL: rust-analyzer scip failed: {idx.stderr[:500]}")
            return 2
        # Freshness is mtime-based and rust-analyzer writes the index after
        # reading sources, so its mtime already dominates. Do not bump it:
        # a future-dated index would mask later edits as fresh.

        client = McpClient(server, workdir, env)
        cases = [json.loads(l) for l in (HERE / "cases.jsonl").read_text().splitlines() if l.strip()]
        results = []
        for case in cases:
            if case.get("touch_file"):
                p = Path(workdir) / case["touch_file"]
                p.write_text(p.read_text() + "\n// touched\n")
            args_map = {"tool": case["tool"], "arguments": case.get("arguments", {})}
            out = client.call(args_map["tool"], args_map["arguments"])
            got_prov = aggregate_provenance(out["data"])
            want_error = bool(case.get("expect_error", False))
            exit_ok = (out["exit"] != 0) if want_error else (out["exit"] == 0)
            ok = (exit_ok
                  and check_expect(case["expect"], out["data"], out.get("error", ""))
                  and check_provenance(case["provenance"], got_prov))
            results.append({"id": case["id"], "ok": ok, "provenance": got_prov,
                            "exit": out["exit"], "secs": out.get("secs", 0)})
            print(f"{'PASS' if ok else 'FAIL'}  {case['id']:32s} prov={got_prov}")
            if not ok:
                print(f"      exit={out['exit']} error={out.get('error', '')} "
                      f"data={json.dumps(out['data'])[:600]}")
        report = {"passed": sum(r["ok"] for r in results),
                  "total": len(results), "results": results}
        Path(args.report).write_text(json.dumps(report, indent=2))
        print(f"\n{report['passed']}/{report['total']} passed")
        return 0 if report["passed"] == report["total"] else 1
    finally:
        if client is not None:
            client.close()
        if not args.keep_workdir:
            shutil.rmtree(workdir, ignore_errors=True)
            shutil.rmtree(home, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
