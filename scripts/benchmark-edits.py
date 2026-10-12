#!/usr/bin/env python3
"""Latency of requests after edits that always produce new content.

`benchmark-lsp.py --post-edit-features` alternates between two texts, so a
server that keeps results by content answers from its caches after the second
edit. Typing never returns to an earlier text. Here every edit changes the open
file to a text the server has not seen:

  body       a literal inside a method body changes
  signature  an extra method is renamed (its declaration changes)

After the diagnostics of each edit arrive, the six feature requests of
`benchmark-lsp.py` are timed. The first edits are dropped (they also load the
code paths). Both servers run the same workload in turn.

usage: benchmark-edits.py --java-home JDK [--sizes 30 500] [--edits 40] [--kinds body signature]
                          [--servers rust upstream] [--trials 1]
"""
import argparse
import importlib.util
import os
from pathlib import Path
import shutil
import statistics
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("benchmark_lsp", ROOT / "scripts/benchmark-lsp.py")
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)


def run(server, size, edits, kind, java_home):
    out = Path(tempfile.mkdtemp(prefix="edits-"))
    temporary = Path(tempfile.mkdtemp(prefix="jb-"))
    path, text = bench.project(out / f"project-{size}", size)
    uri, root_uri = path.as_uri(), path.parents[2].as_uri()
    env = dict(os.environ, JAVA_HOME=str(java_home), TMPDIR=str(temporary), JDTLS_LOG="error")
    for key in ("JDTLS_ORACLE_HOME", "JDTLS_ORACLE", "JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "_JAVA_OPTIONS"):
        env.pop(key, None)
    command = ([str(ROOT / "target/release/jdtls-rust"), "-data", str(temporary / "data")] if server == "rust"
               else [str(ROOT / "scripts/oracle-jdtls.sh"), str(temporary / "data")])
    stderr = (out / "stderr.log").open("wb")
    client = bench.Client(command, env, stderr)
    latencies = {}
    try:
        client.folders = [{"name": "BenchProject", "uri": root_uri}]
        capabilities = {"workspace": {"workspaceFolders": True, "configuration": True},
                        "textDocument": {"hover": {"contentFormat": ["markdown"]},
                                         "completion": {"completionItem": {"snippetSupport": True,
                                                                           "documentationFormat": ["markdown"]}},
                                         "documentSymbol": {"hierarchicalDocumentSymbolSupport": True}}}
        client.request("initialize", {
            "processId": os.getpid(), "rootUri": root_uri, "workspaceFolders": client.folders,
            "capabilities": capabilities,
            "initializationOptions": {"javaHome": str(java_home), "workspaceFolders": [root_uri],
                "settings": {"java": {"autobuild": {"enabled": True},
                    "configuration": {"updateBuildConfiguration": "automatic"},
                    "import": {"maven": {"enabled": False}, "gradle": {"enabled": False}}}}}})
        client.notify("initialized", {})
        client.wait(lambda m: m.get("method") == "language/status" and m["params"].get("type") == "ServiceReady")
        client.request("java/buildWorkspace", True)
        client.notify("textDocument/didOpen",
                      {"textDocument": {"uri": uri, "languageId": "java", "version": 1, "text": text}})
        doc = {"textDocument": {"uri": uri}}
        pos = bench.position(text, "helper.value", len("helper.va"))
        requests = {
            "hover": ("textDocument/hover", {**doc, "position": pos}),
            "definition": ("textDocument/definition", {**doc, "position": pos}),
            "completion": ("textDocument/completion", {**doc, "position": pos, "context": {"triggerKind": 1}}),
            "documentSymbol": ("textDocument/documentSymbol", doc),
            "workspaceSymbol": ("workspace/symbol", {"query": "Cell00"}),
            "references": ("textDocument/references", {**doc, "position": pos, "context": {"includeDeclaration": True}}),
        }
        expected = {}
        for _ in range(6):
            for feature, (method, params) in requests.items():
                response, _ = client.request(method, params)
                expected[feature] = bench.canonical(feature, response)
        anchor = "    public int run() { return helper.value(); }"
        for index in range(edits):
            extra = (f"    public int extra() {{ return {index}; }}" if kind == "body"
                     else f"    public int extra{index}() {{ return 0; }}")
            edit = text.replace(anchor, anchor + "\n" + extra)
            client.notifications = [m for m in client.notifications
                                    if m.get("method") != "textDocument/publishDiagnostics"]
            started = time.monotonic()
            client.notify("textDocument/didChange", {"textDocument": {"uri": uri, "version": index + 2},
                                                     "contentChanges": [{"text": edit}]})
            client.wait(lambda m: m.get("method") == "textDocument/publishDiagnostics"
                        and m["params"].get("uri") == uri, timeout=30)
            latencies.setdefault("diagnostics", []).append((time.monotonic() - started) * 1000)
            for feature, (method, params) in requests.items():
                response, latency = client.request(method, params)
                # The edit is elsewhere in the file: the answers about `helper.value()` stay the same.
                if feature in ("hover", "definition", "references", "workspaceSymbol") \
                        and bench.canonical(feature, response) != expected[feature]:
                    raise RuntimeError(f"{server}: {feature} changed after edit {index}")
                latencies.setdefault(feature, []).append(latency)
    finally:
        client.close()
        stderr.close()
        shutil.rmtree(temporary, ignore_errors=True)
        shutil.rmtree(out, ignore_errors=True)
    return latencies


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--java-home", type=Path, required=True)
    parser.add_argument("--sizes", type=int, nargs="+", default=[30, 500])
    parser.add_argument("--edits", type=int, default=40)
    parser.add_argument("--kinds", nargs="+", choices=["body", "signature"], default=["body", "signature"])
    parser.add_argument("--servers", nargs="+", choices=["rust", "upstream"], default=["rust", "upstream"])
    parser.add_argument("--trials", type=int, default=1)
    args = parser.parse_args()
    skip = min(5, args.edits // 4)
    for size in args.sizes:
        for kind in args.kinds:
            samples = {server: {} for server in args.servers}
            for trial in range(args.trials):
                order = args.servers if trial % 2 == 0 else list(reversed(args.servers))
                for server in order:
                    for feature, values in run(server, size, args.edits, kind, args.java_home.resolve()).items():
                        samples[server].setdefault(feature, []).extend(values[skip:])
            print(f"== {size + 1} classes, {kind} edits ({args.edits} edits x {args.trials} trials, first {skip} dropped)")
            print(f"{'':18s}" + "".join(f"{server + ' median':>16s}{'p95':>9s}" for server in args.servers))
            for feature in samples[args.servers[0]]:
                row = f"{feature:18s}"
                for server in args.servers:
                    values = sorted(samples[server][feature])
                    row += f"{statistics.median(values):16.2f}{bench.percentile(values, .95):9.2f}"
                print(row, flush=True)


if __name__ == "__main__":
    main()
