#!/usr/bin/env python3
"""List the `#[ignore = "..."]` tests of tests/ and src/ as a Markdown table.

Usage: scripts/list-ignored.py [--count]

Used to keep the "Ignored tests" section of docs/PARITY_STATUS.md accurate: the reason
lives next to the test, this prints it grouped by file.
"""
import glob
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
IGNORE = re.compile(r'#\[ignore(?:\s*=\s*"((?:[^"\\]|\\.)*)")?\s*\]')
FN = re.compile(r"\bfn\s+(\w+)")


def entries():
    files = sorted(glob.glob(os.path.join(ROOT, "tests", "*.rs"))) + sorted(
        glob.glob(os.path.join(ROOT, "src", "**", "*.rs"), recursive=True)
    )
    for path in files:
        text = open(path, encoding="utf-8").read()
        for m in IGNORE.finditer(text):
            fn = FN.search(text, m.end())
            reason = (m.group(1) or "").replace('\\"', '"').replace("\\\\", "\\")
            yield os.path.relpath(path, ROOT), fn.group(1) if fn else "?", reason


def main():
    rows = list(entries())
    if "--count" in sys.argv:
        print(len(rows))
        return
    print("| File | Test | Reason |")
    print("|---|---|---|")
    for path, fn, reason in rows:
        print(f"| `{path}` | `{fn}` | {reason.replace('|', '\\|')} |")


if __name__ == "__main__":
    main()
