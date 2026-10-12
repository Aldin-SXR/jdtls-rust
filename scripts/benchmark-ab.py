#!/usr/bin/env python3
"""Interleaved A/B of the same release binary: arm A = default, arm B = env override.

Absolute numbers drift by tens of percent between runs on a shared machine, so
compare configurations by alternating them within one invocation.

usage: benchmark-ab.py OUTDIR ROUNDS SIZE REQUESTS EDITS NAME=VALUE [NAME=VALUE ...]
Arm B sets the given environment variables (for example JDTLS_NAV_NO_TARGETED=1,
JDTLS_BRIDGE_NO_WARMUP=1, JDTLS_BRIDGE_SEQUENTIAL=1). The post-edit workload is
included unless AB_NO_POST_EDIT is set. Prints the median of per-run medians.
"""
import json, os, statistics, subprocess, sys
from pathlib import Path

out, rounds, size, requests, edits = Path(sys.argv[1]), int(sys.argv[2]), sys.argv[3], sys.argv[4], sys.argv[5]
override = dict(a.split("=", 1) for a in sys.argv[6:])
root = Path(__file__).resolve().parents[1]
results = {"A": [], "B": []}
for r in range(rounds):
    for arm in (("A", "B") if r % 2 == 0 else ("B", "A")):
        env = dict(os.environ)
        if arm == "B":
            env.update(override)
        d = out / f"{arm}{r}"
        subprocess.run(["python3", str(root / "scripts/benchmark-lsp.py"), "--output", str(d),
                        "--java-home", os.environ.get("AB_JAVA_HOME", str(Path.home() / ".local/jdks/jdk25")), "--sizes", size, "--trials", "1",
                        "--requests", requests, "--edits", edits, "--servers", "rust"] + ([] if os.environ.get("AB_NO_POST_EDIT") else ["--post-edit-features"]),
                       env=env, cwd=root, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        g = json.loads((d / "summary.json").read_text())["groups"][0]
        results[arm].append({k: v["median_ms"] for k, v in g["requests"].items()})
        results[arm][-1]["_warm_s"] = g["metrics"]["warm_wall_ms"]["median"] / 1000
        results[arm][-1]["_cpu"] = g["metrics"]["total_cpu_seconds"]["median"]
        results[arm][-1]["_idle_pss_mib"] = g["metrics"]["idle_pss_bytes"]["median"] / 2**20
        for k in ("first_hover_ms", "first_definition_ms", "first_completion_ms", "first_references_ms", "first_feature_set_ready_ms"):
            results[arm][-1]["_" + k] = g["metrics"][k]["median"]
keys = [k for k in results["A"][0]]
print(f"{'':28s}{'A':>9s}{'B':>9s}{'B/A':>7s}")
for k in keys:
    a = statistics.median(x[k] for x in results["A"])
    b = statistics.median(x[k] for x in results["B"])
    print(f"{k:28s}{a:9.2f}{b:9.2f}{b / a:7.2f}")
