# jdtls-rust

A Java language server that ports Eclipse JDT LS to Rust, with Eclipse JDT and
ECJ providing Java compilation and binding resolution through a shared JVM
bridge. The aim is familiar JDT LS editor behavior with faster startup, lower
memory use, and less repeated semantic work.

Rust handles the LSP connection, documents, project model, indexing, and much of
the feature and edit logic. Tree-sitter provides syntax trees; the embedded Java
bridge supplies compiler diagnostics, bindings, formatting, and other JDT
services. Java is still required at runtime.

## Performance against Eclipse JDT LS

The latest recorded comparison, from **October 12, 2026**, used an optimized Rust
build and **Eclipse JDT LS 1.58.0** on the same Linux machine and JDK. In the
measured workload, the port completed warm editor requests **3.0–3.5× faster**,
started and built **3.3–5.8× faster**, and used **40–49% less idle memory**.

| Measurement | 31 classes: Rust / Eclipse | 501 classes: Rust / Eclipse |
|---|---:|---:|
| Startup + forced full build | 0.54 / 3.16 s | 1.19 / 3.87 s |
| Startup + build + first six editor requests | 0.76 / 6.05 s | 1.44 / 6.92 s |
| First completion request | 24 / 164 ms | 42 / 160 ms |
| 240 warm editor requests | 0.46 / 1.38 s | 0.58 / 2.02 s |
| Idle memory, total PSS | 556 / 1,087 MiB | 647 / 1,087 MiB |
| Total observed process CPU | 14.1 / 34.6 CPU s | 20.1 / 46.2 CPU s |

These are medians from five paired trials on synthetic, dependency-free Java
projects. Memory and CPU include **both the Rust server and its Java bridge**.
The warm workload repeats hover, definition, prefix completion, document symbols,
workspace symbols, and references. The benchmark checks response equivalence.

This measures a specific workload, rather than every Java project. Large real
Maven/Gradle workspaces, long sessions, and many clients need separate measurement.
The bridge also performs background warm-up, and broad library searches can use
substantially more memory than the idle figures above. See the
[performance report](docs/PERFORMANCE.md) for request latency, matched-heap
controls, requests after edits, methodology, and reproduction commands.

## Choosing between the servers

Use jdtls-rust when fast workspace startup, lower idle memory, and responsive
completion and navigation are priorities on a Unix system. A JDK is still
required, and your editor must be configured to launch the Rust executable.

Use Eclipse JDT LS when matching your existing Java editor setup takes priority,
especially for extensions or refactorings you have not verified against the
port. The [comparison](docs/PERFORMANCE.md) explains the performance gains and
compatibility trade-offs so you can evaluate your own workspace.

## Features and compatibility

- Completion, hover and Javadoc, signature help, and inlay hints.
- Definitions, references, implementations, call and type hierarchies.
- Diagnostics, formatting, semantic tokens, symbols, and folding.
- Quick fixes, assists, refactorings, import organization, and code generation.
- Maven, Gradle, Eclipse, and unmanaged Java projects; multiple workspace roots.
- JDT LS Java extension requests, source attachments, and class-file contents.

The compatibility target is JDT LS **1.58.0**. The port uses upstream test
fixtures and checks behavior against the real Java server. Some compatibility
gaps remain; review [parity status](docs/PARITY_STATUS.md) for features your
workflow depends on.

## Build and run

Use Linux or another Unix environment, Rust/Cargo, a C compiler, Maven, and a
JDK 21 or newer. JDK 25 was used for the performance measurements. The bridge
currently uses Unix domain sockets.

```sh
export JAVA_HOME=/path/to/jdk-25
export PATH="$JAVA_HOME/bin:$PATH"
cargo build --release
```

Cargo invokes Maven to build `ecj-bridge/` and embeds its shaded JAR in the Rust
binary. The first build needs access to the Cargo and Maven dependency
repositories. Maven must be available when building a server with semantic
features; a build without Maven embeds an empty bridge stub.

Configure your editor's Java LSP client to launch:

```sh
/absolute/path/to/jdtls-rust/target/release/jdtls-rust -data /path/to/workspace-data
```

The default transport is LSP over standard input/output; logs go to standard
error. Give each workspace its own `-data` directory and pass its root through
the client's LSP initialization. The bridge is extracted and started
automatically, and compatible server instances can share a JVM daemon.

For diagnostics or bridge tuning:

```sh
JDTLS_LOG=debug target/release/jdtls-rust -data /path/to/workspace-data
JDTLS_BRIDGE_JVM_OPTIONS='-Xms256m -Xmx2G' \
  target/release/jdtls-rust -data /path/to/workspace-data
```

Bridge JVM options take effect when a new daemon starts.

## Development

```sh
cargo test --test lsp
cargo test --test semantic_cache_regressions
```

To compare a harness-based suite with Eclipse JDT LS, install the reference
distribution at `.oracle/jdtls-1.58.0/` as described in the
[porting guide](docs/PORTING.md), then run:

```sh
JDTLS_ORACLE=1 cargo test --test handlers_hover_handler_test
```

`scripts/run-parity-tests.sh` runs the full multi-JDK matrix; its header lists the
required JDKs and fixture dependencies. For architecture, upstream behavior, and
test conventions, see the [porting guide](docs/PORTING.md).

The maintained documentation is this README, the
[performance report](docs/PERFORMANCE.md), the
[porting guide](docs/PORTING.md), and [parity status](docs/PARITY_STATUS.md).
Older dated performance reports and raw benchmark output are kept locally;
the published result snapshot accompanies the performance report.

License: EPL-2.0, as declared in [Cargo.toml](Cargo.toml).
