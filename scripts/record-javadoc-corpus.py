#!/usr/bin/env python3
"""Record Javadoc Markdown/plain-text fixtures using the real jdt.ls converters."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--out", type=Path, default=ROOT / "tests/fixtures/javadoc_corpus")
args = parser.parse_args()
oracle = Path(os.environ.get("JDTLS_ORACLE_HOME", ROOT / ".oracle/jdtls-1.58.0"))
classpath = str(oracle / "plugins/*")
jdk = os.environ.get("JAVA_HOME")
tool = lambda name: str(Path(jdk) / "bin" / name) if jdk else name

with tempfile.TemporaryDirectory(prefix="jdtls-javadoc-corpus-") as temporary:
    directory = Path(temporary)
    source = ROOT / "eclipse.jdt.ls/org.eclipse.jdt.ls.tests/src/org/eclipse/jdt/ls/core/internal/javadoc/AbstractJavadocConverterTest.java"
    # Keep unsigned test helpers outside the signed product package.
    helper = directory / "AbstractJavadocConverterTest.java"
    helper.write_text(source.read_text().replace(
        "package org.eclipse.jdt.ls.core.internal.javadoc;", "package parity.corpus;"))
    subprocess.run([tool("javac"), "-cp", classpath, "-d", temporary,
                    str(helper), str(ROOT / "scripts/oracle/JavadocCorpus.java")], check=True)
    subprocess.run([tool("java"), "-cp", classpath + os.pathsep + temporary,
                    "parity.corpus.JavadocCorpus", str(args.out.resolve())], check=True)
