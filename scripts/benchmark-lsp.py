#!/usr/bin/env python3
"""Compare release Rust and native jdt.ls over real stdio LSP.

Fresh metadata and bridge socket per trial; Linux process-session telemetry
includes Java helpers. No project dependencies or network downloads are needed.
"""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import queue
import shutil
import signal
import statistics
import subprocess
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
TICKS = os.sysconf("SC_CLK_TCK")
PAGE = os.sysconf("SC_PAGE_SIZE")


class Telemetry:
    def __init__(self, session):
        self.session = session
        self.stop = threading.Event()
        self.cpu = {}
        self.samples = []
        self.members = {}
        self.lock = threading.Lock()
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()

    def sample(self, pss=False):
        rss, proportional, processes = 0, 0, []
        for entry in Path("/proc").iterdir():
            if not entry.name.isdigit():
                continue
            try:
                fields = (entry / "stat").read_text().rsplit(")", 1)[1].split()
                if int(fields[3]) != self.session:
                    continue
                pid = int(entry.name)
                self.cpu[pid] = (int(fields[11]) + int(fields[12])) / TICKS
                resident = int(fields[21]) * PAGE
                rss += resident
                cmd = (entry / "cmdline").read_bytes().replace(b"\0", b" ").decode(errors="replace")
                self.members[pid] = cmd
                process = {"pid": pid, "rss_bytes": resident, "command": cmd}
                process["cpu_seconds"] = self.cpu[pid]
                if pss:
                    for line in (entry / "smaps_rollup").read_text().splitlines():
                        if line.startswith("Pss:"):
                            value = int(line.split()[1]) * 1024
                            proportional += value
                            process["pss_bytes"] = value
                            break
                processes.append(process)
            except (FileNotFoundError, ProcessLookupError, PermissionError, ValueError):
                continue
        result = {"time": time.monotonic(), "rss_bytes": rss,
                  "cpu_seconds": sum(self.cpu.values()), "processes": processes}
        if pss:
            result["pss_bytes"] = proportional
        self.samples.append(result)
        return result

    def snapshot(self):
        with self.lock:
            return self.sample(pss=True)

    def run(self):
        while not self.stop.is_set():
            with self.lock:
                self.sample()
            self.stop.wait(0.1)

    def finish(self):
        self.stop.set()
        self.thread.join()


class Client:
    def __init__(self, command, env, stderr):
        self.start = time.monotonic()
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, stderr=stderr,
                                        env=env, start_new_session=True)
        self.telemetry = Telemetry(self.process.pid)
        self.messages = queue.Queue()
        self.notifications = []
        self.next_id = 1
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        try:
            while True:
                size = None
                while True:
                    line = self.process.stdout.readline()
                    if not line:
                        raise EOFError("server stdout closed")
                    if line in (b"\r\n", b"\n"):
                        break
                    if line.lower().startswith(b"content-length:"):
                        size = int(line.split(b":", 1)[1])
                body = bytearray()
                while len(body) < size:
                    chunk = self.process.stdout.read(size - len(body))
                    if not chunk:
                        raise EOFError("short LSP body")
                    body.extend(chunk)
                self.messages.put(json.loads(body))
        except Exception as error:
            self.messages.put(error)

    def send(self, message):
        body = json.dumps({"jsonrpc": "2.0", **message}).encode()
        self.process.stdin.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
        self.process.stdin.flush()

    def notify(self, method, params):
        self.send({"method": method, "params": params})

    def next(self, deadline):
        message = self.messages.get(timeout=max(0.001, deadline - time.monotonic()))
        if isinstance(message, Exception):
            raise message
        if "id" in message and "method" in message:
            method = message["method"]
            if method == "workspace/configuration":
                result = [None] * len(message["params"]["items"])
            elif method == "workspace/workspaceFolders":
                result = self.folders
            else:
                result = None
            self.send({"id": message["id"], "result": result})
        return message

    def request(self, method, params, timeout=180):
        request_id = self.next_id
        self.next_id += 1
        started = time.monotonic()
        self.send({"id": request_id, "method": method, "params": params})
        while True:
            message = self.next(started + timeout)
            if message.get("id") == request_id and "method" not in message:
                if "error" in message:
                    raise RuntimeError(f"{method}: {message['error']}")
                return message.get("result"), (time.monotonic() - started) * 1000
            if "id" not in message:
                self.notifications.append(message)

    def wait(self, predicate, timeout=180):
        for index, message in enumerate(self.notifications):
            if predicate(message):
                return self.notifications.pop(index)
        deadline = time.monotonic() + timeout
        while True:
            message = self.next(deadline)
            if predicate(message):
                return message
            if "id" not in message:
                self.notifications.append(message)

    def close(self):
        try:
            self.request("shutdown", None, timeout=3)
            self.notify("exit", None)
        except Exception:
            pass
        # The bridge deliberately survives LSP shutdown. Kill only this fresh
        # session, including its helpers, so the next trial starts cold.
        try:
            os.killpg(self.process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            os.killpg(self.process.pid, signal.SIGKILL)
            self.process.wait()
        self.telemetry.finish()


def project(directory, size):
    if directory.exists():
        shutil.rmtree(directory)
    source = directory / "src/bench"
    source.mkdir(parents=True)
    (directory / ".project").write_text('''<?xml version="1.0" encoding="UTF-8"?>
<projectDescription><name>BenchProject</name><comment></comment><projects></projects>
<buildSpec><buildCommand><name>org.eclipse.jdt.core.javabuilder</name><arguments></arguments></buildCommand></buildSpec>
<natures><nature>org.eclipse.jdt.core.javanature</nature></natures></projectDescription>''')
    (directory / ".classpath").write_text('''<?xml version="1.0" encoding="UTF-8"?>
<classpath><classpathentry kind="src" path="src"/><classpathentry kind="con" path="org.eclipse.jdt.launching.JRE_CONTAINER"/>
<classpathentry kind="output" path="bin"/></classpath>''')
    prefs = directory / ".settings"
    prefs.mkdir()
    (prefs / "org.eclipse.jdt.core.prefs").write_text('''eclipse.preferences.version=1
org.eclipse.jdt.core.compiler.compliance=21
org.eclipse.jdt.core.compiler.source=21
org.eclipse.jdt.core.compiler.codegen.targetPlatform=21
''')
    for i in range(size):
        (source / f"Cell{i:04d}.java").write_text(f'''package bench;
/** Project cell number {i}. */
public class Cell{i:04d} {{
    /** Returns this cell's numeric value. */
    public int value() {{ return {i}; }}
    public Cell{(i+1)%size:04d} next() {{ return new Cell{(i+1)%size:04d}(); }}
    public int nextValue() {{ return next().value(); }}
}}
''')
    text = '''package bench;
/** Entry point for the benchmark. */
public class Bench {
    private Cell0000 helper = new Cell0000();
    public int run() { return helper.value(); }
}
'''
    path = source / "Bench.java"
    path.write_text(text)
    return path, text


def position(text, marker, shift=0):
    offset = text.index(marker) + shift
    return {"line": text[:offset].count("\n"),
            "character": len(text[:offset].rsplit("\n", 1)[-1])}


def canonical(feature, result):
    if feature == "completion":
        items = result.get("items", []) if isinstance(result, dict) else result
        normalized = []
        for item in items:
            item = {key: value for key, value in item.items() if key != "data"}
            if "command" in item:
                item["command"] = {key: value for key, value in item["command"].items() if key != "arguments"}
            normalized.append(json.dumps(item, sort_keys=True))
        return sorted(normalized)
    if feature in ("definition", "references"):
        items = result if isinstance(result, list) else [result]
        return sorted(json.dumps({"uri": item.get("uri", item.get("targetUri")),
                                  "range": item.get("range", item.get("targetSelectionRange"))}, sort_keys=True)
                      for item in items)
    if feature == "documentSymbol":
        def symbols(items):
            return [(item["name"], item["kind"], symbols(item.get("children", []))) for item in items]
        return symbols(result)
    if feature == "workspaceSymbol":
        return sorted((item["name"], item["kind"], item.get("containerName")) for item in result)
    return result


def trial(server, size, repeat, args):
    name = f"{size}-{repeat}-{server}"
    trial_dir = args.output / name
    trial_dir.mkdir(parents=True, exist_ok=True)
    path, text = project(args.output / f"project-{size}", size)
    uri = path.as_uri()
    root_uri = path.parents[2].as_uri()
    temporary = Path(tempfile.mkdtemp(prefix="jb-"))
    env = dict(os.environ, JAVA_HOME=str(args.java_home), TMPDIR=str(temporary), JDTLS_LOG="error")
    for key in ("JDTLS_ORACLE_HOME", "JDTLS_ORACLE", "JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "_JAVA_OPTIONS"):
        env.pop(key, None)
    if args.jvm_options:
        env["JAVA_TOOL_OPTIONS"] = args.jvm_options
    command = ([str(ROOT / "target/release/jdtls-rust"), "-data", str(temporary / "data")]
               if server == "rust" else [str(ROOT / "scripts/oracle-jdtls.sh"), str(temporary / "data")])
    stderr = (trial_dir / "stderr.log").open("wb")
    client = Client(command, env, stderr)
    results = {"server": server, "classes": size + 1, "repeat": repeat, "metrics": {},
               "latencies_ms": {}, "responses": {}, "canonical": {}, "command": command}
    metrics = results["metrics"]
    try:
        client.folders = [{"name": "BenchProject", "uri": root_uri}]
        capabilities = {"workspace": {"workspaceFolders": True, "configuration": True},
                        "textDocument": {
                            "hover": {"contentFormat": ["markdown"]},
                            "completion": {"completionItem": {"snippetSupport": True,
                                           "documentationFormat": ["markdown"]}},
                            "documentSymbol": {"hierarchicalDocumentSymbolSupport": True}}}
        init = {"processId": os.getpid(), "rootUri": root_uri, "workspaceFolders": client.folders,
                "capabilities": capabilities,
                "initializationOptions": {"javaHome": str(args.java_home), "workspaceFolders": [root_uri],
                    "settings": {"java": {"autobuild": {"enabled": True},
                        "configuration": {"updateBuildConfiguration": "automatic"},
                        "import": {"maven": {"enabled": False}, "gradle": {"enabled": False}}}}}}
        _, metrics["initialize_ms"] = client.request("initialize", init)
        client.notify("initialized", {})
        client.wait(lambda m: m.get("method") == "language/status" and m["params"].get("type") == "ServiceReady")
        metrics["service_ready_ms"] = (time.monotonic() - client.start) * 1000
        status, metrics["full_build_ms"] = client.request("java/buildWorkspace", True)
        results["build_status"] = status
        class_count = len(list((path.parents[2] / "bin").rglob("*.class")))
        results["compiled_class_count"] = class_count
        if class_count != size + 1:
            raise RuntimeError(f"Expected {size + 1} compiled classes, found {class_count}")
        metrics["ready_and_build_ms"] = (time.monotonic() - client.start) * 1000
        results["startup_resources"] = client.telemetry.snapshot()
        profile_pid = None
        if args.jfr:
            java_processes = [process for process in results["startup_resources"]["processes"]
                              if "/bin/java " in process["command"]]
            profile_pid = max(java_processes, key=lambda process: process["rss_bytes"])["pid"]
            subprocess.run([str(args.java_home / "bin/jcmd"), str(profile_pid), "JFR.start",
                            "name=benchmark", "settings=profile", f"filename={trial_dir / 'java.jfr'}"],
                           check=True, stdout=stderr, stderr=stderr)
        client.notify("textDocument/didOpen", {"textDocument": {"uri": uri, "languageId": "java", "version": 1, "text": text}})
        doc = {"textDocument": {"uri": uri}}
        value_pos = position(text, "helper.value", len("helper.va"))
        requests = {
            "hover": ("textDocument/hover", {**doc, "position": value_pos}),
            "definition": ("textDocument/definition", {**doc, "position": value_pos}),
            "completion": ("textDocument/completion", {**doc, "position": position(text, "helper.value", len("helper.va")),
                           "context": {"triggerKind": 1}}),
            "documentSymbol": ("textDocument/documentSymbol", doc),
            "workspaceSymbol": ("workspace/symbol", {"query": "Cell00"}),
            "references": ("textDocument/references", {**doc, "position": value_pos, "context": {"includeDeclaration": True}}),
        }
        for feature, (method, params) in requests.items():
            response, latency = client.request(method, params)
            if not response or isinstance(response, dict) and "items" in response and not response["items"]:
                raise RuntimeError(f"Empty {feature} response; cannot benchmark equivalent useful work")
            results["responses"][feature] = response
            results["canonical"][feature] = canonical(feature, response)
            metrics[f"first_{feature}_ms"] = latency
            results["latencies_ms"][feature] = []
        metrics["first_feature_set_ready_ms"] = (time.monotonic() - client.start) * 1000
        # Equal request-count warmup, followed by interleaved timed editor work.
        for _ in range(5):
            for method, params in requests.values():
                client.request(method, params)
        before = client.telemetry.snapshot()
        started = time.monotonic()
        for _ in range(args.requests):
            for feature, (method, params) in requests.items():
                response, latency = client.request(method, params)
                if canonical(feature, response) != results["canonical"][feature]:
                    raise RuntimeError(f"{feature} output changed during repeated requests")
                results["latencies_ms"][feature].append(latency)
        after = client.telemetry.snapshot()
        metrics["warm_wall_ms"] = (time.monotonic() - started) * 1000
        metrics["warm_cpu_seconds"] = after["cpu_seconds"] - before["cpu_seconds"]
        # Synchronization latency includes each server's normal edit debounce.
        results["latencies_ms"]["diagnostics"] = []
        if args.post_edit_features:
            results["post_edit_responses"] = []
            for feature in requests:
                results["latencies_ms"][f"post_edit_{feature}"] = []
        for index in range(args.edits):
            broken = index % 2 == 0
            if args.post_edit_features:
                # Keep the measured call and its position valid while another
                # method introduces the error. Every edit changes the compiler
                # snapshot, including the fixes back to the original source.
                edit = text.replace("    public int run() { return helper.value(); }",
                    "    public int run() { return helper.value(); }\n"
                    "    public void broken() { helper.missingMethod(); }") if broken else text
            else:
                edit = text.replace("helper.value()", "helper.missingMethod()") if broken else text
            client.notifications = [m for m in client.notifications if m.get("method") != "textDocument/publishDiagnostics"]
            started = time.monotonic()
            client.notify("textDocument/didChange", {"textDocument": {"uri": uri, "version": index + 2},
                           "contentChanges": [{"text": edit}]})
            def diagnostic_matches(m):
                if m.get("method") != "textDocument/publishDiagnostics" or m["params"].get("uri") != uri:
                    return False
                errors = [d for d in m["params"]["diagnostics"] if d.get("severity") == 1]
                return bool(errors) == broken and (not broken or any("missingMethod" in d["message"] for d in errors))
            message = client.wait(diagnostic_matches, timeout=30)
            results["latencies_ms"]["diagnostics"].append((time.monotonic() - started) * 1000)
            results.setdefault("diagnostic_responses", []).append(message["params"])
            if args.post_edit_features:
                responses = {}
                for feature, (method, params) in requests.items():
                    response, latency = client.request(method, params)
                    if feature != "documentSymbol" and canonical(feature, response) != results["canonical"][feature]:
                        raise RuntimeError(f"{feature} semantic output changed after editing an unrelated method")
                    responses[feature] = response
                    results["latencies_ms"][f"post_edit_{feature}"].append(latency)
                results["post_edit_responses"].append(responses)
        time.sleep(2)
        idle = client.telemetry.snapshot()
        metrics["idle_rss_bytes"] = idle["rss_bytes"]
        metrics["idle_pss_bytes"] = idle["pss_bytes"]
        metrics["total_cpu_seconds"] = idle["cpu_seconds"]
        metrics["peak_rss_bytes"] = max(sample["rss_bytes"] for sample in client.telemetry.samples)
        metrics["observed_wall_ms"] = (time.monotonic() - client.start) * 1000
        results["idle_resources"] = idle
        results["sampled_processes"] = client.telemetry.members
        if profile_pid is not None:
            subprocess.run([str(args.java_home / "bin/jcmd"), str(profile_pid), "JFR.stop", "name=benchmark"],
                           check=True, stdout=stderr, stderr=stderr)
    finally:
        client.close()
        stderr.close()
        (trial_dir / "telemetry.json").write_text(json.dumps(client.telemetry.samples, indent=2))
        (trial_dir / "result.json").write_text(json.dumps(results, indent=2))
        shutil.rmtree(temporary, ignore_errors=True)
    return results


def percentile(values, fraction):
    values = sorted(values)
    return values[max(0, math.ceil(len(values) * fraction) - 1)]


def summarize(results, output):
    summary = {"groups": [], "equivalence": []}
    for size in sorted({r["classes"] for r in results}):
        for server in ("rust", "upstream"):
            group = [r for r in results if r["classes"] == size and r["server"] == server]
            if not group:
                continue
            data = {"classes": size, "server": server, "trials": len(group), "metrics": {}, "requests": {}}
            for key in group[0]["metrics"]:
                values = [r["metrics"][key] for r in group]
                data["metrics"][key] = {"median": statistics.median(values), "min": min(values), "max": max(values)}
            for key in group[0]["latencies_ms"]:
                values = [value for r in group for value in r["latencies_ms"][key]]
                data["requests"][key] = {"count": len(values), "median_ms": statistics.median(values),
                                         "p95_ms": percentile(values, .95)}
            for key, offset in (("diagnostics_error", 0), ("diagnostics_clear", 1)):
                values = [value for r in group for value in r["latencies_ms"]["diagnostics"][offset::2]]
                if values:
                    data["requests"][key] = {"count": len(values), "median_ms": statistics.median(values),
                                             "p95_ms": percentile(values, .95)}
            summary["groups"].append(data)
        for repeat in sorted({r["repeat"] for r in results}):
            pair = [r for r in results if r["classes"] == size and r["repeat"] == repeat]
            if len(pair) == 2:
                equal = {feature: pair[0]["canonical"][feature] == pair[1]["canonical"][feature]
                         for feature in pair[0]["canonical"]}
                full_equal = {}
                for feature in pair[0]["responses"]:
                    first = pair[0]["responses"][feature]
                    second = pair[1]["responses"][feature]
                    if feature in ("definition", "references", "workspaceSymbol"):
                        first = sorted(first, key=lambda item: json.dumps(item, sort_keys=True))
                        second = sorted(second, key=lambda item: json.dumps(item, sort_keys=True))
                    full_equal[feature] = first == second
                full_equal["all_diagnostic_updates"] = pair[0]["diagnostic_responses"] == pair[1]["diagnostic_responses"]
                if "post_edit_responses" in pair[0]:
                    def normalize_edits(edits):
                        return [{feature: sorted(response, key=lambda item: json.dumps(item, sort_keys=True))
                                if feature in ("definition", "references", "workspaceSymbol") else response
                                for feature, response in edit.items()} for edit in edits]
                    full_equal["all_post_edit_features"] = (normalize_edits(pair[0]["post_edit_responses"])
                                                            == normalize_edits(pair[1]["post_edit_responses"]))
                summary["equivalence"].append({"classes": size, "repeat": repeat, "equal": equal,
                                                "full_response_equality": full_equal})
    (output / "summary.json").write_text(json.dumps(summary, indent=2))
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--java-home", type=Path, required=True)
    parser.add_argument("--sizes", type=int, nargs="+", default=[30, 500])
    parser.add_argument("--trials", type=int, default=5)
    parser.add_argument("--requests", type=int, default=40)
    parser.add_argument("--edits", type=int, default=10)
    parser.add_argument("--servers", nargs="+", choices=["rust", "upstream"], default=["rust", "upstream"])
    parser.add_argument("--jvm-options", default="", help="JAVA_TOOL_OPTIONS for both servers, e.g. '-Xms256m -Xmx2G'")
    parser.add_argument("--jfr", action="store_true", help="Record Java execution samples; profiling runs are not timing baselines")
    parser.add_argument("--post-edit-features", action="store_true",
                        help="Request all six features after each diagnostic update to measure cache invalidation costs")
    args = parser.parse_args()
    if min([args.trials, args.requests, args.edits, *args.sizes]) <= 0:
        parser.error("sizes, trials, requests and edits must be positive")
    args.output = args.output.resolve()
    args.java_home = args.java_home.resolve()
    args.output.mkdir(parents=True, exist_ok=True)
    metadata = {"arguments": {k: str(v) if isinstance(v, Path) else v for k, v in vars(args).items()},
                "git_head": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
                "dirty_tree": subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT, text=True),
                "rust_binary_sha256": hashlib.sha256((ROOT / "target/release/jdtls-rust").read_bytes()).hexdigest(),
                "java_version": subprocess.run([str(args.java_home / "bin/java"), "-version"], capture_output=True, text=True).stderr,
                "cpu": subprocess.check_output(["lscpu"], text=True), "memory": Path("/proc/meminfo").read_text(),
                "load_start": os.getloadavg(), "date_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}
    (args.output / "metadata.json").write_text(json.dumps(metadata, indent=2))
    results = []
    for size in args.sizes:
        for repeat in range(args.trials):
            order = args.servers if repeat % 2 == 0 else list(reversed(args.servers))
            for server in order:
                print(f"START {server} {size + 1} classes trial {repeat + 1}", flush=True)
                result = trial(server, size, repeat, args)
                results.append(result)
                m = result["metrics"]
                print(f"DONE ready+build={m['ready_and_build_ms'] / 1000:.2f}s "
                      f"warm={m['warm_wall_ms'] / 1000:.2f}s "
                      f"idle PSS={m['idle_pss_bytes'] / 1048576:.1f}MiB "
                      f"peak RSS={m['peak_rss_bytes'] / 1048576:.1f}MiB", flush=True)
                summarize(results, args.output)
    metadata["load_end"] = os.getloadavg()
    (args.output / "metadata.json").write_text(json.dumps(metadata, indent=2))
    print(f"Results: {args.output / 'summary.json'}", flush=True)


if __name__ == "__main__":
    main()
