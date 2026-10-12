#!/usr/bin/env python3
"""Audit annotated upstream methods by name, without claiming they pass.

Comments and Java fixture strings are removed before recognizing annotations.
Run from any directory; optionally write a JSON report with --json PATH.
"""
import argparse
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]
UPSTREAM_ROOTS = (
    ROOT / "eclipse.jdt.ls/org.eclipse.jdt.ls.tests/src",
    ROOT / "eclipse.jdt.ls/org.eclipse.jdt.ls.tests.syntaxserver/src",
)
EXPLICIT_PORTS = {
    ("handlers/InitHandlerTest", "testJavaImportExclusions"): "src/server.rs",
    ("handlers/InitHandlerTest", "testMavenSettings"): "src/features/preferences.rs",
}
FILTER_PORT = "src/features/inlay_hint_filter.rs"


def snake(name):
    name = re.sub(r"(.)([A-Z][a-z]+)", r"\1_\2", name)
    return re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", name).lower()


def normalized(name):
    return name.replace("_", "").lower()


def strip_java(text):
    tokens = r'//[^\n]*|/\*[\s\S]*?\*/|"""[\s\S]*?"""|"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\''
    return re.sub(tokens, lambda match: re.sub(r"[^\n]", " ", match[0]), text)


def functions(text):
    return set(re.findall(r"\bfn\s+(\w+)\s*\(", text))


def unit_modules():
    modules = {}
    for path in (ROOT / "src").rglob("*.rs"):
        lines = path.read_text().splitlines()
        for index, line in enumerate(lines):
            match = re.match(r"^(\s*)mod (\w+) \{", line)
            if not match:
                continue
            body = []
            for child in lines[index + 1:]:
                if child == match[1] + "}":
                    break
                body.append(child)
            modules.setdefault(match[2], set()).update(functions("\n".join(body)))
    return modules


def audit():
    modules = unit_modules()
    unmatched = []
    classes = set()
    total = 0
    for base in UPSTREAM_ROOTS:
        if not base.is_dir():
            raise FileNotFoundError(f"Missing upstream checkout: {base}")
        for path in sorted(base.rglob("*.java")):
            text = strip_java(path.read_text())
            methods = []
            for annotation in re.finditer(r"^\s*@(?:Test|ParameterizedTest)\b", text, re.M):
                method = re.search(r"^\s*(?:public\s+)?(?:final\s+)?(?:static\s+)?void\s+(\w+)\s*\(",
                                   text[annotation.end():], re.M)
                if method:
                    methods.append(method[1])
            if not methods:
                continue
            cls = str(path).split("/core/internal/")[-1][:-5]
            classes.add(cls)
            total += len(methods)
            parts = cls.split("/")
            name = snake(parts[-1])
            port = ROOT / "tests" / ("_".join(parts[:-1] + [name]) + ".rs")
            names = set(modules.get(name, ()))
            if port.is_file():
                names.update(functions(port.read_text()))
            for method in methods:
                explicit = EXPLICIT_PORTS.get((cls, method))
                if cls == "handlers/InlayHintFilterManagerTest":
                    explicit = FILTER_PORT
                available = names | (functions((ROOT / explicit).read_text()) if explicit else set())
                if normalized(method) not in {normalized(candidate) for candidate in available}:
                    unmatched.append({"class": cls, "method": method, "expected_port": str(port.relative_to(ROOT))})
    adapters = [str(path.relative_to(ROOT)) for path in sorted((ROOT / "tests").glob("*.rs"))
                if "unimplemented!(" in path.read_text()]
    return {"coverage": "method names; execution and implementation require separate verification",
            "upstream_classes": len(classes), "annotated_methods": total,
            "unmatched": unmatched, "unimplemented_adapter_files": adapters}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", type=Path)
    args = parser.parse_args()
    report = audit()
    if args.json:
        args.json.write_text(json.dumps(report, indent=2) + "\n")
    print(f"{report['annotated_methods']} annotated methods in {report['upstream_classes']} upstream classes; "
          f"{len(report['unmatched'])} unmatched names.")
    for item in report["unmatched"]:
        print(f"Missing: {item['class']}.{item['method']} ({item['expected_port']})")
    for path in report["unimplemented_adapter_files"]:
        print(f"Unimplemented test adapter: {path}")
    return int(bool(report["unmatched"]))


if __name__ == "__main__":
    raise SystemExit(main())
