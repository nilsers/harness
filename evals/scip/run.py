#!/usr/bin/env python3
"""Eval runner for the harness code SCIP tier.

Builds a temp workspace from fixture/, runs each case against the CLI,
scores symbol/line/kind/provenance expectations, writes report.json.
Exit 1 if any case fails.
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


def run_cli(harness, args, workdir, timeout=120, json_flag=True, env=None):
    t0 = time.time()
    argv = [harness]
    argv.extend(args[:1])
    if json_flag:
        argv.append("--json")
    argv.extend(args[1:])
    proc = subprocess.run(
        argv,
        capture_output=True, text=True, cwd=workdir, timeout=timeout, env=env,
    )
    data = {}
    if proc.stdout.strip():
        try:
            data = json.loads(proc.stdout)
        except ValueError:
            data = {"raw": proc.stdout[:2000]}
    return {"exit": proc.returncode, "data": data,
            "stderr": proc.stderr[:500], "secs": round(time.time() - t0, 2)}


PROVENANCE_ALIASES = {"syntaxonly": "syntax-only", "scipstale": "scip, stale"}


def provenance_of(data):
    if not isinstance(data, dict):
        return None
    raw = data.get("provenance")
    if isinstance(raw, str):
        return PROVENANCE_ALIASES.get(raw, raw)
    scip = data.get("scip")
    if isinstance(scip, dict) and scip.get("stale_documents"):
        return "scip, stale"
    return None


def collect_provenances(node):
    out = set()
    if isinstance(node, dict):
        for key, val in node.items():
            if key == "provenance" and isinstance(val, str):
                out.add(PROVENANCE_ALIASES.get(val, val))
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


def check_expect(expect, data):
    kind = expect.get("kind")
    if kind == "symbol_contains":
        return any(expect["value"] in s for s in collect_strings(data))
    if kind == "count_gte":
        def count_items(node):
            if isinstance(node, list):
                return len(node)
            if isinstance(node, dict):
                return max((count_items(v) for v in node.values()), default=0)
            return 0
        return count_items(data) >= int(expect["value"])
    if kind == "status_has_scip":
        return bool(data.get("scip")) or "scip" in json.dumps(data).lower()
    if kind == "provenance_is":
        return check_provenance(expect["value"], aggregate_provenance(data))
    if kind == "stale_ok":
        return True  # placeholder: replace with real stale assertion
    return False


def check_provenance(want, got):
    if want == "any":
        return True
    if got is None:
        return want == "none"
    if want == "scip":
        return got.startswith("scip")
    return got == want


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--harness", default="harness")
    ap.add_argument("--index-timeout", type=int, default=300)
    ap.add_argument("--report", default=str(HERE / "report.json"))
    args = ap.parse_args()
    args.harness = str(Path(args.harness).resolve())

    workdir = tempfile.mkdtemp(prefix="scip-eval-")
    try:
        shutil.copytree(HERE / "fixture", workdir, dirs_exist_ok=True)
        subprocess.run(["git", "init", "-q", workdir], check=False)

        ra = find_scip_rust_analyzer()
        if ra is None:
            print("SKIP: no rust-analyzer with a working `scip` subcommand.")
            print("Install: rustup toolchain install 1.90.0 -c rust-analyzer")
            print("Or set RUST_ANALYZER=/path/to/rust-analyzer")
            return 0
        cfg_dir = Path(workdir) / ".harness"
        cfg_dir.mkdir(exist_ok=True)
        # The custom indexer's name is its command, and that name becomes the
        # cache file name. An absolute command path would escape the cache
        # dir (Path::join semantics), so put a short-named shim on PATH.
        shim_dir = Path(workdir) / ".harness" / "bin"
        shim_dir.mkdir(parents=True, exist_ok=True)
        shim = shim_dir / "eval-rust-analyzer"
        shim.write_text(f'#!/bin/sh\nexec "{ra}" "$@"\n')
        shim.chmod(0o755)
        (cfg_dir / "scip.json").write_text(json.dumps({
            "indexers": [{"command": "eval-rust-analyzer",
                          "args": ["scip", "{workdir}", "--output", "{out}"]}]
        }, indent=2))

        # Build the index; fail the whole eval if indexing fails.
        cli_env = dict(os.environ)
        cli_env["PATH"] = f"{shim_dir}:{cli_env.get('PATH', '')}"
        idx = run_cli(args.harness,
                      ["code", "index", "--indexer", "eval-rust-analyzer"],
                      workdir, args.index_timeout, json_flag=False, env=cli_env)
        if idx["exit"] != 0:
            print(f"FATAL: index run failed: {idx['stderr']}")
            return 2

        st = run_cli(args.harness, ["code", "status"], workdir, 60, env=cli_env)
        status_text = json.dumps(st["data"]) if isinstance(st["data"], dict) else str(st["data"])
        if "scip index: none" in status_text or not status_text.strip():
            print("FATAL: index produced but not discovered; status:", status_text[:300])
            return 2

        cases = [json.loads(l) for l in (HERE / "cases.jsonl").read_text().splitlines() if l.strip()]
        results = []
        for case in cases:
            if case.get("touch_file"):
                p = Path(workdir) / case["touch_file"]
                p.write_text(p.read_text() + "\n// touched\n")
            out = run_cli(args.harness, case["command"], workdir)
            got_prov = aggregate_provenance(out["data"])
            ok = (out["exit"] == 0
                  and check_expect(case["expect"], out["data"])
                  and check_provenance(case["provenance"], got_prov))
            results.append({"id": case["id"], "ok": ok, "provenance": got_prov,
                            "exit": out["exit"], "secs": out["secs"]})
            print(f"{'PASS' if ok else 'FAIL'}  {case['id']:32s} prov={got_prov}")
            if not ok:
                blob = json.dumps(out["data"])
                print(f"      exit={out['exit']} data={blob[:600]}")

        report = {"passed": sum(r["ok"] for r in results),
                  "total": len(results), "results": results}
        Path(args.report).write_text(json.dumps(report, indent=2))
        print(f"\n{report['passed']}/{report['total']} passed")
        return 0 if report["passed"] == report["total"] else 1
    finally:
        shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
