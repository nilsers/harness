"""Preloaded `harness` (`h`) Python API for context-efficient agent workflows."""

from __future__ import annotations

from dataclasses import dataclass, field
import json
import os
import re
import shlex
import socket
import subprocess
import time
from typing import Any, Iterable, Optional, Union

DEFAULT_TIMEOUT_SECS = 300
MAX_TIMEOUT_SECS = 900


@dataclass
class TestFailure:
    """Structured representation of a single failed test."""

    name: str
    location: Optional[str] = None
    message: str = ""
    output: str = ""

    def snippet(self, max_lines: int = 12) -> str:
        """Return a compact excerpt of the failure output (at most `max_lines` lines)."""
        text = self.output.strip() or self.message.strip()
        if not text:
            return "(no failure output)"
        lines = text.splitlines()
        limit = max(1, int(max_lines))
        if len(lines) <= limit:
            return "\n".join(lines)
        omitted = len(lines) - limit
        return "\n".join(lines[:limit]) + f"\n... (+{omitted} more lines)"


@dataclass
class TestRun:
    """Structured result of `h.run_tests(...)`, kept in Python memory to save LLM context."""

    ok: bool
    runner: str
    command: str
    exit_code: int
    timed_out: bool
    duration_secs: float
    passed: int = 0
    failed: int = 0
    ignored: int = 0
    passed_names: list[str] = field(default_factory=list)
    failures: list[TestFailure] = field(default_factory=list)
    compile_errors: list[str] = field(default_factory=list)
    stdout: str = ""
    stderr: str = ""

    @property
    def failed_names(self) -> set[str]:
        return {f.name for f in self.failures}

    def summary(self, max_failures: int = 10) -> str:
        """Return a compact summary suitable for printing into LLM context."""
        status = "TIMEOUT" if self.timed_out else ("PASS" if self.ok else "FAIL")
        lines = [
            f"{status}: {self.passed} passed, {self.failed} failed, {self.ignored} ignored "
            f"({self.duration_secs:.2f}s) [{self.runner}]"
        ]
        limit = max(1, int(max_failures))

        if self.compile_errors:
            lines.append(f"compile errors ({len(self.compile_errors)}):")
            for err in self.compile_errors[:limit]:
                lines.append(f"  - {err}")
            if len(self.compile_errors) > limit:
                lines.append(f"  ... (+{len(self.compile_errors) - limit} more compile errors)")

        if self.failures:
            lines.append(f"failures ({len(self.failures)}):")
            for fail in self.failures[:limit]:
                loc = f" ({fail.location})" if fail.location else ""
                msg = f": {fail.message}" if fail.message else ""
                lines.append(f"  - {fail.name}{loc}{msg}")
            if len(self.failures) > limit:
                lines.append(f"  ... (+{len(self.failures) - limit} more failures)")
        elif not self.ok and not self.compile_errors and not self.timed_out:
            tail = [ln for ln in (self.stderr or self.stdout).splitlines() if ln.strip()][-5:]
            if tail:
                lines.append("output tail:")
                for ln in tail:
                    lines.append(f"  {ln}")

        return "\n".join(lines)

    def grep(self, pattern: str, ignore_case: bool = False) -> list[str]:
        """Search raw stdout and stderr in memory using a regex pattern."""
        flags = re.IGNORECASE if ignore_case else 0
        rx = re.compile(pattern, flags)
        combined = self.stdout
        if self.stderr:
            combined = f"{combined}\n{self.stderr}" if combined else self.stderr
        return [line for line in combined.splitlines() if rx.search(line)]

    def diff(self, other: "TestRun") -> dict[str, list[str]]:
        """Compare this run (before) against `other` (after)."""
        before = self.failed_names
        after = other.failed_names
        return {
            "newly_passed": sorted(before - after),
            "newly_failed": sorted(after - before),
            "still_failing": sorted(before & after),
        }

    def rerun_failed(self, timeout: int = DEFAULT_TIMEOUT_SECS) -> "TestRun":
        """Re-run only the failing tests from this run."""
        names = [f.name for f in self.failures]
        if not names:
            return TestRun(
                ok=True,
                runner=self.runner,
                command="(no failed tests to rerun)",
                exit_code=0,
                timed_out=False,
                duration_secs=0.0,
            )
        if self.runner == "cargo":
            return run_tests(runner="cargo", args=["--", *names, "--exact"], timeout=timeout)
        if self.runner == "pytest":
            return run_tests(runner="pytest", args=names, timeout=timeout)
        return run_tests(runner="custom", cmd=self.command, timeout=timeout)


@dataclass
class CheckResult:
    """Structured result of `h.fmt_check()` or `h.clippy()`, kept in Python memory."""

    ok: bool
    name: str
    command: str
    exit_code: int
    timed_out: bool
    duration_secs: float
    issues: list[str] = field(default_factory=list)
    stdout: str = ""
    stderr: str = ""

    def summary(self, max_issues: int = 10) -> str:
        """Return a compact summary of the check result."""
        status = "TIMEOUT" if self.timed_out else ("PASS" if self.ok else "FAIL")
        lines = [f"{self.name}: {status} ({self.duration_secs:.2f}s)"]
        limit = max(1, int(max_issues))
        if self.issues:
            for issue in self.issues[:limit]:
                lines.append(f"  - {issue}")
            if len(self.issues) > limit:
                lines.append(f"  ... (+{len(self.issues) - limit} more issues)")
        elif not self.ok and not self.timed_out:
            tail = [ln for ln in (self.stderr or self.stdout).splitlines() if ln.strip()][-5:]
            for ln in tail:
                lines.append(f"  {ln}")
        return "\n".join(lines)

    def grep(self, pattern: str, ignore_case: bool = False) -> list[str]:
        """Search raw stdout and stderr in memory using a regex pattern."""
        flags = re.IGNORECASE if ignore_case else 0
        rx = re.compile(pattern, flags)
        combined = self.stdout
        if self.stderr:
            combined = f"{combined}\n{self.stderr}" if combined else self.stderr
        return [line for line in combined.splitlines() if rx.search(line)]


@dataclass
class VerifyRun:
    """Structured result of `h.verify()` (fmt_check + clippy + run_tests)."""

    ok: bool
    fmt: CheckResult
    clippy: Optional[CheckResult]
    tests: Optional[TestRun]
    duration_secs: float

    def summary(self, max_issues: int = 10) -> str:
        """Return a compact multi-step verification summary."""
        status = "PASS" if self.ok else "FAIL"
        lines = [f"VERIFY {status} ({self.duration_secs:.2f}s):"]
        lines.append("  " + self.fmt.summary(max_issues).replace("\n", "\n  "))
        if self.clippy is not None:
            lines.append("  " + self.clippy.summary(max_issues).replace("\n", "\n  "))
        else:
            lines.append("  clippy: SKIPPED")
        if self.tests is not None:
            lines.append("  tests: " + self.tests.summary(max_issues).replace("\n", "\n  "))
        else:
            lines.append("  tests: SKIPPED")
        return "\n".join(lines)


def _detect_runner(workdir: str = ".") -> str:
    if os.path.isfile(os.path.join(workdir, "Cargo.toml")):
        return "cargo"
    for marker in ("pytest.ini", "pyproject.toml", "setup.cfg", "conftest.py"):
        if os.path.isfile(os.path.join(workdir, marker)):
            return "pytest"
    return "custom"


def _parse_cargo_output(stdout: str, stderr: str) -> dict:
    passed_names: list[str] = []
    failed_order: list[str] = []
    ignored_count = 0

    test_line_rx = re.compile(r"^test\s+(\S+)\s+\.\.\.\s+(ok|FAILED|ignored)\b")
    for line in stdout.splitlines():
        m = test_line_rx.match(line)
        if not m:
            continue
        name, status = m.group(1), m.group(2)
        if status == "ok":
            passed_names.append(name)
        elif status == "FAILED":
            if name not in failed_order:
                failed_order.append(name)
        elif status == "ignored":
            ignored_count += 1

    # Accumulate summary lines across multiple test binaries (unit, integration, doc tests).
    summary_rx = re.compile(
        r"^test result:\s+(?:ok|FAILED)\.\s+(\d+)\s+passed;\s+(\d+)\s+failed;\s+(\d+)\s+ignored;"
    )
    sum_passed = 0
    sum_failed = 0
    sum_ignored = 0
    for line in stdout.splitlines():
        m = summary_rx.match(line)
        if m:
            sum_passed += int(m.group(1))
            sum_failed += int(m.group(2))
            sum_ignored += int(m.group(3))

    # Extract per-test failure detail blocks: `---- <name> stdout ----`
    block_header_rx = re.compile(r"^----\s+(.+?)\s+stdout\s+----$")
    panic_new_rx = re.compile(r"panicked at ([^:\n]+:\d+:\d+):")
    panic_old_rx = re.compile(r"panicked at '([^']*)',\s*([^\s:]+:\d+:\d+)")

    failure_blocks: dict[str, str] = {}
    lines = stdout.splitlines()
    i = 0
    while i < len(lines):
        hm = block_header_rx.match(lines[i])
        if hm:
            name = hm.group(1).strip()
            buf: list[str] = []
            i += 1
            while i < len(lines):
                ln = lines[i]
                if (
                    block_header_rx.match(ln)
                    or ln == "failures:"
                    or ln.startswith("test result:")
                ):
                    break
                buf.append(ln)
                i += 1
            failure_blocks[name] = "\n".join(buf).strip()
            if name not in failed_order:
                failed_order.append(name)
            continue
        i += 1

    failures: list[TestFailure] = []
    for name in failed_order:
        raw_block = failure_blocks.get(name, "")
        location: Optional[str] = None
        message = ""

        if raw_block:
            block_lines = raw_block.splitlines()
            for idx, ln in enumerate(block_lines):
                m_new = panic_new_rx.search(ln)
                if m_new:
                    location = m_new.group(1)
                    # Next non-empty line is typically the assertion/panic message.
                    for nxt in block_lines[idx + 1 :]:
                        if nxt.strip():
                            message = nxt.strip()
                            break
                    break
                m_old = panic_old_rx.search(ln)
                if m_old:
                    message = m_old.group(1).strip()
                    location = m_old.group(2)
                    break
            if not message:
                for ln in block_lines:
                    if ln.strip():
                        message = ln.strip()
                        break

        failures.append(
            TestFailure(name=name, location=location, message=message, output=raw_block)
        )

    # Extract Rust compiler errors from stderr (if build failed before tests ran).
    compile_errors: list[str] = []
    err_lines = stderr.splitlines()
    err_rx = re.compile(r"^error(?:\[E\d+\])?:\s+(.+)$")
    loc_rx = re.compile(r"^\s*-->\s+(.+)$")
    ignore_err_rx = re.compile(r"^error:\s+(?:test failed\b|\d+\s+targets?\s+failed:)")
    for idx, ln in enumerate(err_lines):
        if err_rx.match(ln) and not ignore_err_rx.match(ln):
            entry = ln.strip()
            if idx + 1 < len(err_lines):
                lm = loc_rx.match(err_lines[idx + 1])
                if lm:
                    entry = f"{entry} ({lm.group(1).strip()})"
            compile_errors.append(entry)

    return {
        "passed": max(len(passed_names), sum_passed),
        "failed": max(len(failures), sum_failed),
        "ignored": max(ignored_count, sum_ignored),
        "passed_names": passed_names,
        "failures": failures,
        "compile_errors": compile_errors,
    }


def _parse_pytest_output(stdout: str, stderr: str) -> dict:
    passed_names: list[str] = []
    failures_by_name: dict[str, TestFailure] = {}
    failure_order: list[str] = []

    passed_rx_1 = re.compile(r"^(\S+::\S+)\s+PASSED\b")
    passed_rx_2 = re.compile(r"^PASSED\s+(\S+)")
    failed_rx = re.compile(r"^FAILED\s+(\S+?)(?:\s+-\s+(.*))?$")

    for line in stdout.splitlines():
        m = passed_rx_1.match(line) or passed_rx_2.match(line)
        if m:
            passed_names.append(m.group(1))
            continue
        fm = failed_rx.match(line)
        if fm:
            name = fm.group(1)
            msg = (fm.group(2) or "").strip()
            if name not in failures_by_name:
                failures_by_name[name] = TestFailure(name=name, message=msg)
                failure_order.append(name)
            elif msg and not failures_by_name[name].message:
                failures_by_name[name].message = msg

    # Parse `___ test_name ___` failure sections for location and output.
    sec_rx = re.compile(r"^_{3,}\s+(.+?)\s+_{3,}$")
    loc_rx = re.compile(r"^([^:\s][^:]*\.py:\d+):")
    lines = stdout.splitlines()
    i = 0
    while i < len(lines):
        sm = sec_rx.match(lines[i])
        if sm:
            short_name = sm.group(1).strip()
            buf: list[str] = []
            i += 1
            while i < len(lines):
                ln = lines[i]
                if sec_rx.match(ln) or ln.startswith("====") or ln.startswith("FAILED "):
                    break
                buf.append(ln)
                i += 1
            block = "\n".join(buf).strip()
            loc: Optional[str] = None
            for ln in buf:
                lm = loc_rx.match(ln.strip())
                if lm:
                    loc = lm.group(1)
                    break
            matched = None
            for full_name in failure_order:
                if full_name == short_name or full_name.endswith(f"::{short_name}"):
                    matched = failures_by_name[full_name]
                    break
            if matched is None:
                matched = TestFailure(name=short_name)
                failures_by_name[short_name] = matched
                failure_order.append(short_name)
            if loc and not matched.location:
                matched.location = loc
            if block and not matched.output:
                matched.output = block
            continue
        i += 1

    # Summary counts from the final `=== ... ===` line.
    passed = len(passed_names)
    failed = len(failure_order)
    ignored = 0
    for line in reversed(stdout.splitlines()):
        if "passed" in line or "failed" in line or "skipped" in line:
            mp = re.search(r"(\d+)\s+passed", line)
            mf = re.search(r"(\d+)\s+failed", line)
            ms = re.search(r"(\d+)\s+skipped", line)
            if mp or mf or ms:
                if mp:
                    passed = max(passed, int(mp.group(1)))
                if mf:
                    failed = max(failed, int(mf.group(1)))
                if ms:
                    ignored = max(ignored, int(ms.group(1)))
                break

    return {
        "passed": passed,
        "failed": failed,
        "ignored": ignored,
        "passed_names": passed_names,
        "failures": [failures_by_name[n] for n in failure_order],
        "compile_errors": [],
    }


def _normalize_args(args: Optional[Union[Iterable[str], str]]) -> list[str]:
    if args is None:
        return []
    if isinstance(args, str):
        return shlex.split(args)
    return [str(a) for a in args]


def run_tests(
    filter: Optional[str] = None,
    runner: str = "auto",
    args: Optional[Union[Iterable[str], str]] = None,
    cmd: Optional[str] = None,
    timeout: int = DEFAULT_TIMEOUT_SECS,
) -> TestRun:
    """Run the project's test suite silently and return a structured `TestRun`.

    Raw stdout/stderr stay in Python memory on the returned `TestRun` object so you
    can inspect `.summary()`, `.failures`, `.compile_errors`, `.grep(...)`, `.diff(...)`,
    or `.rerun_failed()` without dumping verbose logs into LLM context.
    """
    clamped_timeout = max(1, min(int(timeout), MAX_TIMEOUT_SECS))
    extra = _normalize_args(args)

    if cmd is not None:
        effective_runner = runner if runner != "auto" else "custom"
        argv = ["bash", "-c", cmd]
        display_cmd = cmd
    else:
        effective_runner = _detect_runner(".") if runner == "auto" else runner
        if effective_runner == "cargo":
            argv = ["cargo", "test"]
            if filter:
                argv.append(filter)
            argv.extend(extra)
            display_cmd = " ".join(shlex.quote(a) for a in argv)
        elif effective_runner == "pytest":
            argv = ["pytest", "-v", "--tb=short"]
            if filter:
                argv.extend(["-k", filter])
            argv.extend(extra)
            display_cmd = " ".join(shlex.quote(a) for a in argv)
        else:
            raise ValueError(
                f"Cannot auto-detect test runner (got runner={effective_runner!r}). "
                "Pass `cmd='...'` or `runner='cargo'|'pytest'`."
            )

    start = time.monotonic()
    timed_out = False
    try:
        proc = subprocess.run(
            argv,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=clamped_timeout,
        )
        exit_code = proc.returncode
        stdout = proc.stdout or ""
        stderr = proc.stderr or ""
    except subprocess.TimeoutExpired as exc:
        timed_out = True
        exit_code = -1
        raw_out = exc.stdout or ""
        raw_err = exc.stderr or ""
        stdout = raw_out.decode("utf-8", "replace") if isinstance(raw_out, bytes) else raw_out
        stderr = raw_err.decode("utf-8", "replace") if isinstance(raw_err, bytes) else raw_err

    duration = time.monotonic() - start

    if effective_runner == "cargo":
        parsed = _parse_cargo_output(stdout, stderr)
    elif effective_runner == "pytest":
        parsed = _parse_pytest_output(stdout, stderr)
    else:
        parsed = {
            "passed": 0,
            "failed": 0 if (exit_code == 0 and not timed_out) else 1,
            "ignored": 0,
            "passed_names": [],
            "failures": [],
            "compile_errors": [],
        }

    return TestRun(
        ok=(exit_code == 0 and not timed_out),
        runner=effective_runner,
        command=display_cmd,
        exit_code=exit_code,
        timed_out=timed_out,
        duration_secs=duration,
        passed=parsed["passed"],
        failed=parsed["failed"],
        ignored=parsed["ignored"],
        passed_names=parsed["passed_names"],
        failures=parsed["failures"],
        compile_errors=parsed["compile_errors"],
        stdout=stdout,
        stderr=stderr,
    )


def _run_subprocess(argv: list[str], timeout: int) -> tuple[int, bool, float, str, str]:
    clamped_timeout = max(1, min(int(timeout), MAX_TIMEOUT_SECS))
    start = time.monotonic()
    timed_out = False
    try:
        proc = subprocess.run(
            argv,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=clamped_timeout,
        )
        exit_code = proc.returncode
        stdout = proc.stdout or ""
        stderr = proc.stderr or ""
    except subprocess.TimeoutExpired as exc:
        timed_out = True
        exit_code = -1
        raw_out = exc.stdout or ""
        raw_err = exc.stderr or ""
        stdout = raw_out.decode("utf-8", "replace") if isinstance(raw_out, bytes) else raw_out
        stderr = raw_err.decode("utf-8", "replace") if isinstance(raw_err, bytes) else raw_err
    return exit_code, timed_out, time.monotonic() - start, stdout, stderr


def _parse_fmt_issues(stdout: str, stderr: str) -> list[str]:
    issues: list[str] = []
    diff_rx = re.compile(r"^Diff in (.+?):(\d+)")
    seen: set[str] = set()
    for line in (stdout + "\n" + stderr).splitlines():
        m = diff_rx.match(line.strip())
        if m:
            entry = f"{m.group(1)}:{m.group(2)}"
            if entry not in seen:
                seen.add(entry)
                issues.append(f"unformatted: {entry}")
    return issues


def _parse_clippy_issues(stderr: str) -> list[str]:
    issues: list[str] = []
    lines = stderr.splitlines()
    diag_rx = re.compile(r"^(error|warning)(?:\[[^\]]+\])?:\s+(.+)$")
    loc_rx = re.compile(r"^\s*-->\s+(.+)$")
    ignore_rx = re.compile(
        r"^(?:error:\s+could not compile\b|warning:\s+`[^`]+`\s+\([^)]+\)\s+generated\s+\d+\s+warning)"
    )
    for idx, ln in enumerate(lines):
        if diag_rx.match(ln) and not ignore_rx.match(ln):
            entry = ln.strip()
            if idx + 1 < len(lines):
                lm = loc_rx.match(lines[idx + 1])
                if lm:
                    entry = f"{entry} ({lm.group(1).strip()})"
            issues.append(entry)
    return issues


def fmt_check(
    args: Optional[Union[Iterable[str], str]] = None,
    timeout: int = 60,
) -> CheckResult:
    """Run `cargo fmt --check` silently and return a structured `CheckResult`."""
    argv = ["cargo", "fmt", "--check", *_normalize_args(args)]
    display_cmd = " ".join(shlex.quote(a) for a in argv)
    exit_code, timed_out, duration, stdout, stderr = _run_subprocess(argv, timeout)
    issues = [] if (exit_code == 0 and not timed_out) else _parse_fmt_issues(stdout, stderr)
    return CheckResult(
        ok=(exit_code == 0 and not timed_out),
        name="fmt",
        command=display_cmd,
        exit_code=exit_code,
        timed_out=timed_out,
        duration_secs=duration,
        issues=issues,
        stdout=stdout,
        stderr=stderr,
    )


def clippy(
    args: Optional[Union[Iterable[str], str]] = None,
    timeout: int = DEFAULT_TIMEOUT_SECS,
) -> CheckResult:
    """Run `cargo clippy --all-targets -- -D warnings` silently and return `CheckResult`."""
    extra = _normalize_args(args)
    argv = ["cargo", "clippy", "--all-targets", *extra, "--", "-D", "warnings"]
    display_cmd = " ".join(shlex.quote(a) for a in argv)
    exit_code, timed_out, duration, stdout, stderr = _run_subprocess(argv, timeout)
    issues = [] if (exit_code == 0 and not timed_out) else _parse_clippy_issues(stderr)
    return CheckResult(
        ok=(exit_code == 0 and not timed_out),
        name="clippy",
        command=display_cmd,
        exit_code=exit_code,
        timed_out=timed_out,
        duration_secs=duration,
        issues=issues,
        stdout=stdout,
        stderr=stderr,
    )


def verify(
    filter: Optional[str] = None,
    fail_fast: bool = False,
    timeout: int = DEFAULT_TIMEOUT_SECS,
) -> VerifyRun:
    """Run full pre-finish verification (`fmt_check`, `clippy`, `run_tests`) silently."""
    start = time.monotonic()
    fmt_res = fmt_check(timeout=min(timeout, 60))
    if fail_fast and not fmt_res.ok:
        return VerifyRun(
            ok=False,
            fmt=fmt_res,
            clippy=None,
            tests=None,
            duration_secs=time.monotonic() - start,
        )

    clippy_res = clippy(timeout=timeout)
    if fail_fast and not clippy_res.ok:
        return VerifyRun(
            ok=False,
            fmt=fmt_res,
            clippy=clippy_res,
            tests=None,
            duration_secs=time.monotonic() - start,
        )

    tests_res = run_tests(filter=filter, timeout=timeout)
    return VerifyRun(
        ok=(fmt_res.ok and clippy_res.ok and tests_res.ok),
        fmt=fmt_res,
        clippy=clippy_res,
        tests=tests_res,
        duration_secs=time.monotonic() - start,
    )


class CodeResult:
    """Structured result of an `h.code.*` query, kept in Python memory to save LLM context.

    The full JSON payload stays on the object so you can call `.summary()` or
    inspect `.provenance`, `.stale_files`, `.items`, and `.data` directly.
    """

    action: str
    ok: bool
    data: dict
    command: str
    exit_code: int
    timed_out: bool

    def __init__(
        self,
        action: str,
        ok: bool,
        data: dict,
        command: str,
        exit_code: int,
        timed_out: bool,
        stderr: str = "",
    ):
        self.action = action
        self.ok = ok
        self.data = data if isinstance(data, dict) else {}
        self.command = command
        self.exit_code = exit_code
        self.timed_out = timed_out
        self.stderr = stderr or ""

    @property
    def provenance(self) -> Optional[str]:
        """Result provenance: `scip`, `scip, stale`, `syntax-only`, or None."""
        value = self.data.get("provenance")
        if isinstance(value, str):
            return value
        scip = self.data.get("scip")
        if isinstance(scip, dict):
            stale = scip.get("stale_documents") or []
            return "scip, stale" if stale else "scip"
        if self.data.get("stale"):
            return "scip, stale"
        return None

    @property
    def stale_files(self) -> list[str]:
        """Files whose source changed since the SCIP index was built."""
        scip = self.data.get("scip")
        if isinstance(scip, dict):
            stale = scip.get("stale_documents")
            if isinstance(stale, list):
                return [str(item) for item in stale]
        stale = self.data.get("stale_documents")
        if isinstance(stale, list):
            return [str(item) for item in stale]
        return []

    @property
    def items(self) -> list[dict]:
        """Compact item dicts extracted from the payload (bounded list)."""
        out: list[dict] = []
        data = self.data

        def add(kind: str, name: str, path: str = "", line: Any = None, extra: str = ""):
            if len(out) >= 200:
                return
            out.append(
                {"kind": kind, "name": name, "path": path, "line": line, "extra": extra}
            )

        def take_items(key: str, kind: str):
            entries = data.get(key)
            if not isinstance(entries, list):
                return
            for entry in entries[:200]:
                if not isinstance(entry, dict):
                    continue
                item = entry.get("item") if isinstance(entry.get("item"), dict) else entry
                item_path = entry.get("path") or item.get("path") or ""
                span = item.get("span") if isinstance(item.get("span"), dict) else {}
                add(
                    kind,
                    str(item.get("qualified_name") or item.get("name") or "?"),
                    str(item_path),
                    span.get("start_line"),
                    str(item.get("signature") or "")[:80],
                )

        for key, kind in (
            ("items", "outline"),
            ("hits", "search"),
            ("matches", "def"),
            ("entries", "impl"),
        ):
            take_items(key, kind)

        files = data.get("files")
        if isinstance(files, list):
            for entry in files[:200]:
                if not isinstance(entry, dict):
                    continue
                fpath = str(entry.get("path") or "")
                slices = entry.get("slices")
                if isinstance(slices, list):
                    for sl in slices[:50]:
                        if not isinstance(sl, dict):
                            continue
                        span = sl.get("span") if isinstance(sl.get("span"), dict) else {}
                        extra = "[outline]" if sl.get("outlined") else ""
                        add(
                            "slice",
                            str(sl.get("qualified_name") or sl.get("name") or "?"),
                            str(sl.get("path") or fpath),
                            span.get("start_line"),
                            extra,
                        )
                else:
                    add("file", fpath or "?", fpath, None, "")

        for key, kind in (("callers", "caller"), ("callees", "callee")):
            edges = data.get(key)
            if isinstance(edges, list):
                for edge in edges[:200]:
                    if not isinstance(edge, dict):
                        continue
                    add(
                        kind,
                        str(edge.get("qualified_name") or edge.get("symbol") or "?"),
                        str(edge.get("path") or ""),
                        edge.get("call_line"),
                        str(edge.get("excerpt") or "").strip()[:80],
                    )

        affected = data.get("affected")
        if isinstance(affected, list):
            for entry in affected[:200]:
                if not isinstance(entry, dict):
                    continue
                span = entry.get("span") if isinstance(entry.get("span"), dict) else {}
                via = entry.get("via")
                via_text = " -> ".join(str(v) for v in via[:4]) if isinstance(via, list) else ""
                depth = entry.get("depth")
                extra = f"d={depth} {via_text}".strip()
                add(
                    "impact",
                    str(entry.get("qualified_name") or entry.get("symbol") or "?"),
                    str(entry.get("path") or ""),
                    span.get("start_line"),
                    extra[:80],
                )

        groups = data.get("groups")
        if isinstance(groups, list):
            for group in groups[:50]:
                if not isinstance(group, dict):
                    continue
                gpath = str(group.get("path") or "")
                for occ in (group.get("occurrences") or [])[:50]:
                    if not isinstance(occ, dict):
                        continue
                    add(
                        "ref",
                        str(data.get("target") or "?"),
                        gpath,
                        occ.get("line"),
                        str(occ.get("excerpt") or "").strip()[:80],
                    )

        diagnostics = data.get("diagnostics")
        if isinstance(diagnostics, list):
            for diag in diagnostics[:200]:
                if not isinstance(diag, dict):
                    continue
                add(
                    "diag",
                    str(diag.get("kind") or "?"),
                    str(diag.get("path") or ""),
                    diag.get("line"),
                    str(diag.get("excerpt") or "").strip()[:80],
                )

        if not out and isinstance(data.get("text"), str):
            span = data.get("span")
            start = span.get("start_line") if isinstance(span, dict) else None
            add(
                "slice",
                str(data.get("qualified_name") or data.get("name") or "?"),
                str(data.get("path") or ""),
                start,
            )

        if not out and self.data and all(
            isinstance(v, (str, int, float, bool, type(None))) for v in data.values()
        ):
            add("info", self.action, "", None, str(self.data)[:120])

        return out

    def summary(self, max_items: int = 20) -> str:
        """Return a compact one-screen summary suitable for printing into LLM context."""
        limit = max(1, int(max_items))
        status = "OK" if self.ok else ("TIMEOUT" if self.timed_out else "FAIL")
        prov = self.provenance
        prov_part = f" [{prov}]" if prov else ""
        head = f"code {self.action}: {status}{prov_part}"
        if not self.ok:
            detail = self.stderr.strip()
            first = detail.splitlines()[0] if detail else "no output"
            return f"{head}\n  {first}"
        lines = [head]
        stale = self.stale_files
        if stale:
            more = f" +{len(stale) - 5} more" if len(stale) > 5 else ""
            lines.append(f"  stale files ({len(stale)}): {', '.join(stale[:5])}{more}")
        call_edges = self.data.get("call_edges")
        if isinstance(call_edges, list) and call_edges:
            for edge in call_edges[:8]:
                if isinstance(edge, dict):
                    lines.append(
                        f"  edge: {edge.get('from')} -> {edge.get('to')} ({edge.get('path')}:{edge.get('line')})"
                    )
        items = self.items
        if items:
            for item in items[:limit]:
                if item["line"] is not None:
                    loc = f" {item['path']}:{item['line']}"
                elif item["path"]:
                    loc = f" {item['path']}"
                else:
                    loc = ""
                extra = f" — {item['extra']}" if item["extra"] else ""
                lines.append(f"  - [{item['kind']}] {item['name']}{loc}{extra}")
            if len(items) > limit:
                lines.append(f"  ... (+{len(items) - limit} more items)")
        else:
            total = self.data.get("total_errors")
            if isinstance(total, int):
                lines.append(f"  total_errors: {total}")
            else:
                keys = ", ".join(list(self.data)[:8])
                lines.append(f"  (no items; keys: {keys})")
        warnings = self.data.get("warnings")
        if isinstance(warnings, list) and warnings:
            for w in warnings[:5]:
                if isinstance(w, dict):
                    key = f" key={w['key']!r}" if w.get("key") else ""
                    lines.append(
                        f"  ! [{w.get('form')}] {w.get('path')}:{w.get('line')}{key} — {w.get('label')}"
                    )
        return "\n".join(lines)


def _ipc_call(method: str, params: Optional[dict] = None, timeout: float = 60.0) -> Any:
    sock_path = os.environ.get("HARNESS_IPC_SOCKET", "")
    token = os.environ.get("HARNESS_IPC_TOKEN", "")
    if not sock_path or not token:
        raise RuntimeError("Host IPC socket is unavailable")
    payload = json.dumps({
        "token": token,
        "method": method,
        "params": params or {},
    }).encode("utf-8") + b"\n"
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
        sock.settimeout(max(1.0, float(timeout)))
        sock.connect(sock_path)
        sock.sendall(payload)
        chunks = []
        while True:
            chunk = sock.recv(65536)
            if not chunk:
                break
            chunks.append(chunk)
            if b"\n" in chunk:
                break
    raw = b"".join(chunks).decode("utf-8", errors="replace").strip()
    if not raw:
        raise RuntimeError(f"Empty IPC reply for {method}")
    resp = json.loads(raw)
    if not resp.get("ok"):
        raise RuntimeError(resp.get("error") or f"Host IPC error for {method}")
    return resp.get("result")


class _CodeNamespace:
    """`h.code` facade over the host IPC code workspace."""

    def _run_ipc(self, action: str, method: str, params: dict, timeout: int = 60) -> CodeResult:
        try:
            data = _ipc_call(method, params, timeout=float(timeout))
            return CodeResult(
                action=action,
                ok=True,
                data=data if isinstance(data, dict) else {"value": data},
                command=f"ipc:{method}",
                exit_code=0,
                timed_out=False,
                stderr="",
            )
        except Exception as exc:
            return CodeResult(
                action=action,
                ok=False,
                data={},
                command=f"ipc:{method}",
                exit_code=1,
                timed_out=False,
                stderr=str(exc),
            )

    def status(self, timeout: int = 30) -> CodeResult:
        """Backend availability: Tree-sitter languages, SCIP index, indexers."""
        return self._run_ipc("status", "code.status", {}, timeout=timeout)

    def map(self, path: Optional[str] = None, limit: int = 80, timeout: int = 60) -> CodeResult:
        """Ranked repo map of definitions."""
        params = {"limit": max(1, int(limit))}
        if path:
            params["path"] = path
        return self._run_ipc("map", "code.map", params, timeout=timeout)

    def outline(self, file: str, limit: int = 200, timeout: int = 60) -> CodeResult:
        """One file's definitions with line spans."""
        return self._run_ipc(
            "outline", "code.outline", {"file": file, "limit": max(1, int(limit))}, timeout=timeout
        )

    def show(self, target: str, max_lines: int = 120, timeout: int = 60) -> CodeResult:
        """Exact AST slice for `file:symbol` or `file:line`."""
        return self._run_ipc(
            "show", "code.show", {"target": target, "max_lines": max(1, int(max_lines))}, timeout=timeout
        )

    def search(self, query: str, limit: int = 30, timeout: int = 60) -> CodeResult:
        """Ranked definition search across the workspace."""
        return self._run_ipc(
            "search", "code.search", {"query": query, "limit": max(1, int(limit))}, timeout=timeout
        )

    def definition(self, target: str, timeout: int = 60) -> CodeResult:
        """Resolve `file:line[:col]` or a symbol name to definitions."""
        return self._run_ipc("definition", "code.def", {"target": target}, timeout=timeout)

    def references(
        self,
        target: str,
        role: str = "read",
        limit: int = 50,
        timeout: int = 60,
    ) -> CodeResult:
        """Cross-file references; role is def, read, write, or import."""
        return self._run_ipc(
            "references",
            "code.refs",
            {"target": target, "role": role, "limit": max(1, int(limit))},
            timeout=timeout,
        )

    def implementations(self, target: str, limit: int = 50, timeout: int = 60) -> CodeResult:
        """Bidirectional structural impl/inheritance lookup."""
        return self._run_ipc(
            "implementations", "code.impls", {"target": target, "limit": max(1, int(limit))}, timeout=timeout
        )

    refs = references
    impls = implementations

    def callers(self, target: str, limit: int = 50, timeout: int = 60) -> CodeResult:
        """Direct enclosing callers of a symbol."""
        return self._run_ipc(
            "callers", "code.callers", {"target": target, "limit": max(1, int(limit))}, timeout=timeout
        )

    def callees(self, target: str, limit: int = 50, timeout: int = 60) -> CodeResult:
        """Direct workspace symbols called from inside a symbol's body."""
        return self._run_ipc(
            "callees", "code.callees", {"target": target, "limit": max(1, int(limit))}, timeout=timeout
        )

    def impact(
        self, target: str, depth: int = 3, limit: int = 50, timeout: int = 60
    ) -> CodeResult:
        """Transitive blast-radius lookup up to `depth` caller hops."""
        return self._run_ipc(
            "impact",
            "code.impact",
            {"target": target, "depth": max(1, int(depth)), "limit": max(1, int(limit))},
            timeout=timeout,
        )

    def explore(
        self, query: str, max_lines: int = 240, depth: int = 1, timeout: int = 60
    ) -> CodeResult:
        """One-shot bundled context query: call paths plus budgeted source slices."""
        return self._run_ipc(
            "explore",
            "code.explore",
            {"query": query, "max_lines": max(20, int(max_lines)), "depth": max(0, int(depth))},
            timeout=timeout,
        )

    def check(
        self, files: Optional[Union[Iterable[str], str]] = None, timeout: int = 60
    ) -> CodeResult:
        """Syntax diagnostics for files (all workspace files when omitted)."""
        params = {"files": [] if files is None else _normalize_args(files)}
        return self._run_ipc("check", "code.check", params, timeout=timeout)

    def index(
        self,
        indexer: Optional[str] = None,
        timeout: int = 120,
        list_indexers: bool = False,
        incremental: bool = False,
    ) -> CodeResult:
        """Run detected SCIP indexers and cache the produced index."""
        params = {
            "list_indexers": list_indexers,
            "incremental": incremental,
            "timeout_secs": timeout,
        }
        if indexer:
            params["indexer"] = indexer
        return self._run_ipc("index", "code.index", params, timeout=timeout)


code = _CodeNamespace()


class _McpNamespace:
    """`h.mcp` lazy MCP discovery and invocation over host IPC."""

    def search(self, query: str = "", limit: int = 20) -> list[dict]:
        res = _ipc_call("mcp.search", {"query": query, "limit": int(limit)})
        return res if isinstance(res, list) else []

    def describe(self, name: str) -> dict:
        res = _ipc_call("mcp.describe", {"name": name})
        return res if isinstance(res, dict) else {}

    def call(self, name: str, arguments: Optional[dict] = None, **kwargs: Any) -> dict:
        args = dict(arguments or {})
        args.update(kwargs)
        res = _ipc_call(
            "mcp.call",
            {"name": name, "arguments": args},
            timeout=float(MAX_TIMEOUT_SECS),
        )
        return res if isinstance(res, dict) else {"text": str(res), "is_error": False}


class _SkillsNamespace:
    """`h.skills` discovery and loading over host IPC."""

    def list(self) -> list[dict]:
        res = _ipc_call("skills.list", {})
        return res if isinstance(res, list) else []

    def load(self, skill_id: str) -> str:
        res = _ipc_call("skills.load", {"skill_id": skill_id})
        if isinstance(res, dict):
            return str(res.get("prompt") or "")
        return str(res)


class _TasksNamespace:
    """`h.tasks` checklist management over host IPC."""

    def _apply(self, payload: dict) -> str:
        res = _ipc_call("tasks.apply", payload)
        if isinstance(res, dict):
            return str(res.get("text") or "")
        return str(res)

    def plan(self, steps: list[str]) -> str:
        return self._apply({"action": "plan", "steps": list(steps)})

    def add(self, steps: list[str]) -> str:
        return self._apply({"action": "add", "steps": list(steps)})

    def start(self, task_id: int) -> str:
        return self._apply({"action": "start", "id": int(task_id)})

    def done(self, task_id: int, next_id: Optional[int] = None, note: Optional[str] = None) -> str:
        payload: dict[str, Any] = {"action": "done", "id": int(task_id)}
        if next_id is not None:
            payload["next_id"] = int(next_id)
        if note is not None:
            payload["note"] = note
        return self._apply(payload)

    def skip(self, task_id: int, next_id: Optional[int] = None, note: Optional[str] = None) -> str:
        payload: dict[str, Any] = {"action": "skip", "id": int(task_id)}
        if next_id is not None:
            payload["next_id"] = int(next_id)
        if note is not None:
            payload["note"] = note
        return self._apply(payload)

    def fail(self, task_id: int, note: Optional[str] = None) -> str:
        payload: dict[str, Any] = {"action": "fail", "id": int(task_id)}
        if note is not None:
            payload["note"] = note
        return self._apply(payload)

    def list(self) -> str:
        return self._apply({"action": "list"})

    def clear(self) -> str:
        return self._apply({"action": "clear"})



class _DecisionsNamespace:
    """`h.decisions` append-only engineering decision log over host IPC."""

    def append(self, context: str, decision: str, id: Optional[str] = None,
               rationale: Optional[str] = None,
               alternatives: Optional[list[dict]] = None,
               supersedes: Optional[str] = None,
               related: Optional[list[str]] = None,
               assumptions: Optional[str] = None,
               risks: Optional[str] = None,
               reversible: Optional[bool] = None,
               approval: Optional[str] = None,
               outcome: Optional[str] = None) -> str:
        payload: dict[str, Any] = {"context": context, "decision": decision}
        if id is not None:
            payload["id"] = id
        if rationale is not None:
            payload["rationale"] = rationale
        if alternatives is not None:
            payload["alternatives"] = alternatives
        if supersedes is not None:
            payload["supersedes"] = supersedes
        if related is not None:
            payload["related"] = list(related)
        if assumptions is not None:
            payload["assumptions"] = assumptions
        if risks is not None:
            payload["risks"] = risks
        if reversible is not None:
            payload["reversible"] = bool(reversible)
        if approval is not None:
            payload["approval"] = approval
        if outcome is not None:
            payload["outcome"] = outcome
        res = _ipc_call("decisions.append", payload)
        if isinstance(res, dict):
            return str(res.get("text") or "")
        return str(res)

    def list(self) -> list[dict]:
        res = _ipc_call("decisions.list", {})
        if isinstance(res, dict):
            entries = res.get("entries")
            return entries if isinstance(entries, list) else []
        return []

    def markdown(self) -> str:
        res = _ipc_call("decisions.markdown", {})
        if isinstance(res, dict):
            return str(res.get("text") or "")
        return str(res)


mcp = _McpNamespace()
skills = _SkillsNamespace()
tasks = _TasksNamespace()
decisions = _DecisionsNamespace()


_HELP_TOPICS = {
    "run_tests": (
        "h.run_tests(filter=None, runner='auto', args=None, cmd=None, timeout=300) -> TestRun\n"
        "  Run tests silently and parse structured results into a TestRun object.\n"
        "  - filter: test name/substring filter (cargo positional filter or pytest -k).\n"
        "  - runner: 'auto' (detects Cargo.toml / pytest), 'cargo', 'pytest', or 'custom'.\n"
        "  - args: extra CLI args (list[str] or shell string).\n"
        "  - cmd: explicit shell command string (overrides runner argv; still parses if runner='cargo'|'pytest').\n"
        "  - timeout: seconds (clamped to 1..=900)."
    ),
    "TestRun": (
        "TestRun fields:\n"
        "  ok, runner, command, exit_code, timed_out, duration_secs,\n"
        "  passed, failed, ignored, passed_names, failures, compile_errors, stdout, stderr\n"
        "TestRun methods:\n"
        "  .failed_names            -> set[str]\n"
        "  .summary(max_failures=10)-> compact status + failure bullets\n"
        "  .grep(pattern, ignore_case=False) -> list[str] matching stdout/stderr\n"
        "  .diff(other)             -> {'newly_passed', 'newly_failed', 'still_failing'}\n"
        "  .rerun_failed(timeout=300) -> TestRun of only the failing tests"
    ),
    "TestFailure": (
        "TestFailure fields:\n"
        "  name, location (file:line:col or None), message, output\n"
        "TestFailure methods:\n"
        "  .snippet(max_lines=12)   -> compact excerpt of failure output"
    ),
    "verify": (
        "h.verify(filter=None, fail_fast=False, timeout=300) -> VerifyRun\n"
        "  Runs `h.fmt_check()`, `h.clippy()`, and `h.run_tests(filter=filter)` silently.\n"
        "  VerifyRun fields: ok, fmt, clippy, tests, duration_secs; method: .summary(max_issues=10)"
    ),
    "fmt_check": (
        "h.fmt_check(args=None, timeout=60) -> CheckResult\n"
        "  Runs `cargo fmt --check` silently. CheckResult: .ok, .issues, .summary(), .grep(), .stdout, .stderr"
    ),
    "clippy": (
        "h.clippy(args=None, timeout=300) -> CheckResult\n"
        "  Runs `cargo clippy --all-targets -- -D warnings` silently.\n"
        "  CheckResult: .ok, .issues, .summary(), .grep(), .stdout, .stderr"
    ),
    "code": (
        "h.code — structured code intelligence over host IPC:\n"
        "  h.code.status()                        -> CodeResult (backends, indexers, staleness)\n"
        "  h.code.explore(query, max_lines=240, depth=1) -> bundled call paths + budgeted slices\n"
        "  h.code.map(path=None, limit=80)        -> ranked repo map\n"
        "  h.code.outline(file, limit=200)        -> one file's definitions\n"
        "  h.code.show(target, max_lines=120)     -> exact AST slice (or outline for large containers)\n"
        "  h.code.search(query, limit=30)         -> ranked definition search\n"
        "  h.code.definition(target)              -> def for file:line[:col] or symbol (preserves ambiguity)\n"
        "  h.code.references(target, role='read', limit=50) -> cross-file refs + enclosing caller\n"
        "  h.code.callers(target, limit=50)       -> direct enclosing callers\n"
        "  h.code.callees(target, limit=50)       -> direct workspace callees inside target body\n"
        "  h.code.impact(target, depth=3, limit=50) -> transitive blast radius\n"
        "  h.code.implementations(target, limit=50) -> impl/inheritance lookup\n"
        "  h.code.check(files=None)               -> syntax diagnostics\n"
        "  h.code.index(indexer=None, timeout=120, list_indexers=False, incremental=False) -> run SCIP indexers\n"
        "CodeResult: .ok, .data (full JSON), .provenance, .stale_files, .items, .summary(max_items=20)"
    ),
    "CodeResult": (
        "CodeResult fields:\n"
        "  ok, action, exit_code, timed_out, stderr\n"
        "  .data          -> full parsed JSON payload from `harness code --json`\n"
        "  .provenance    -> 'scip' | 'scip, stale' | 'syntax-only' | None\n"
        "  .stale_files   -> list[str] documents stale vs the SCIP index\n"
        "  .items         -> compact [{'kind','name','path','line','extra'}] items\n"
        "  .summary(max_items=20) -> compact status + item bullets"
    ),
}


_attached_images: list[str] = []


def attach_image(path: str) -> str:
    """Attach an image file (PNG, JPEG, WebP, GIF, BMP) for visual inspection in the next round."""
    if not isinstance(path, str) or not path.strip():
        raise ValueError("path must be a non-empty string")
    expanded = os.path.expanduser(path.strip())
    if not os.path.isfile(expanded):
        raise FileNotFoundError(f"Image file not found: {expanded}")
    if len(_attached_images) >= 8:
        raise ValueError("Cannot attach more than 8 images in a single execute_code call")
    _attached_images.append(os.path.abspath(expanded))
    return f"Attached image for visual inspection: {expanded}"


def help(topic: Optional[str] = None) -> str:
    """Return concise API docs for the preloaded `h` (`harness`) module."""
    if topic is not None:
        key = str(topic).strip()
        if key in _HELP_TOPICS:
            return _HELP_TOPICS[key]
        return f"Unknown topic {key!r}. Available topics: {', '.join(_HELP_TOPICS)}"
    return (
        "harness (`h`) Python API — write Python against `h` and print only compact summaries:\n"
        "- h.attach_image(path) -> attach a PNG/JPEG/WebP/GIF/BMP file for visual inspection\n"
        "- h.verify(filter=None, fail_fast=False, timeout=300) -> VerifyRun (fmt + clippy + tests)\n"
        "- h.fmt_check(args=None, timeout=60) / h.clippy(args=None, timeout=300) -> CheckResult\n"
        "- h.run_tests(filter=None, runner='auto', args=None, cmd=None, timeout=300) -> TestRun\n"
        "- TestRun: .ok, .passed, .failed, .ignored, .failures, .compile_errors,\n"
        "           .summary(), .grep(pat), .diff(other), .rerun_failed(), .stdout, .stderr\n"
        "- TestFailure: .name, .location, .message, .output, .snippet(max_lines=12)\n"
        "- h.code.status()/explore/map/outline/show/search/definition/references/callers/callees/impact/implementations/check/index -> CodeResult\n"
        "- h.mcp.search(query='') / h.mcp.describe(name) / h.mcp.call(name, arguments={}) -> lazy MCP tools\n"
        "- h.skills.list() / h.skills.load(skill_id) | h.tasks.plan(steps)/start(id)/done(id, next_id=None)/clear()\n"
        "- h.decisions.append(context, decision, ...)/list()/markdown() -> append-only decision log\n"
        "- CodeResult: .ok, .data, .provenance, .stale_files, .items, .summary(max_items=20)\n"
        "- h.help(topic=None): topics = 'verify', 'fmt_check', 'clippy', 'run_tests', 'TestRun', 'TestFailure', 'code', 'CodeResult'"
    )


__all__ = [
    "CheckResult",
    "CodeResult",
    "TestFailure",
    "TestRun",
    "VerifyRun",
    "attach_image",
    "clippy",
    "decisions",
    "fmt_check",
    "help",
    "mcp",
    "run_tests",
    "skills",
    "tasks",
    "verify",
]
