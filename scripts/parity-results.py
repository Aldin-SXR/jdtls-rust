#!/usr/bin/env python3
"""Preserve tracked fixtures and report Cargo outcomes by test binary and name."""
import base64
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys


def fixtures(action, out):
    manifest = out / "fixtures-before.json"
    if action == "snapshot":
        paths = subprocess.check_output(["git", "ls-files", "-z", "tests/fixtures"]).split(b"\0")
        files = {}
        for raw in paths:
            if not raw:
                continue
            path = Path(os.fsdecode(raw))
            files[str(path)] = None if not path.exists() else {
                "content": base64.b64encode(path.read_bytes()).decode(),
                "mode": path.stat().st_mode & 0o777,
            }
        manifest.write_text(json.dumps(files))
    else:
        for name, saved in json.loads(manifest.read_text()).items():
            path = Path(name)
            if saved is None:
                path.unlink(missing_ok=True)
            else:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(base64.b64decode(saved["content"]))
                path.chmod(saved["mode"])


def stop_bridge(directory):
    # Match exact socket arguments belonging to this run, rather than all bridges.
    for process in Path("/proc").iterdir():
        if not process.name.isdigit():
            continue
        try:
            args = (process / "cmdline").read_bytes().split(b"\0")
            if b"--socket" in args:
                socket = Path(os.fsdecode(args[args.index(b"--socket") + 1]))
                if socket.parent == directory and socket.name.startswith("ecj-bridge-"):
                    os.kill(int(process.name), signal.SIGTERM)
        except (OSError, IndexError):
            pass


def results(out):
    all_failed, all_passed, rows, infrastructure = set(), set(), [], []
    for env in ("jdk25", "jdk21", "jdk25src"):
        passed, failed, ignored = set(), set(), set()
        counts = [0, 0, 0, 0]
        target = "unknown"
        with (out / f"{env}.log").open(errors="replace") as log:
            for line in log:
                running = re.search(r"Running (?:unittests )?(\S+)", line)
                if running:
                    target = running[1].removesuffix(".rs").replace("/", "::")
                    if target.startswith("tests::"):
                        target = target.removeprefix("tests::")
                outcome = re.match(r"test (\S+) \.\.\. (ok|FAILED|ignored)\b", line)
                if outcome:
                    identity = f"{target}::{outcome[1]}"
                    {"ok": passed, "FAILED": failed, "ignored": ignored}[outcome[2]].add(identity)
                summary = re.match(r"test result: .*? (\d+) passed; (\d+) failed; (\d+) ignored;", line)
                if summary:
                    counts[:3] = [old + int(new) for old, new in zip(counts, summary.groups())]
                    counts[3] += 1
        status = int((out / f"{env}.exit").read_text())
        if status and not failed:
            infrastructure.append(f"{env}: cargo exited {status} without a test failure row")
        for suffix, values in (("passed", passed), ("failed", failed), ("ignored", ignored)):
            (out / f"{env}.{suffix}").write_text("".join(f"{name}\n" for name in sorted(values)))
        all_passed.update(passed)
        all_failed.update(failed)
        rows.append((env, *counts, status))
    persistent = sorted(all_failed - all_passed)
    (out / "final.failed").write_text("".join(f"{name}\n" for name in persistent))
    report = ["Fresh parity test results", "", "| Environment | Passed | Failed | Ignored | Completed targets | Cargo exit |",
              "|---|---:|---:|---:|---:|---:|"]
    report.extend("| " + " | ".join(map(str, row)) + " |" for row in rows)
    report.extend(["", f"{len(persistent)} tests failed in every environment that ran them.", ""])
    report.extend(f"- `{name}`" for name in persistent)
    report.extend(["", *infrastructure])
    (out / "report.md").write_text("\n".join(report) + "\n")
    print("\n".join(report))
    return bool(persistent or infrastructure)


if __name__ == "__main__":
    action, directory = sys.argv[1], Path(sys.argv[2]).resolve()
    if action in ("snapshot", "restore"):
        fixtures(action, directory)
    elif action == "stop-bridge":
        stop_bridge(directory)
    elif action == "report":
        sys.exit(results(directory))
    else:
        raise SystemExit(f"Unknown action: {action}")
