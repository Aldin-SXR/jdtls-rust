# Performance: jdtls-rust versus Eclipse JDT LS

The October 12, 2026 measurements show faster startup and lower latency for every
measured editor operation in the port, with lower idle memory and total observed
CPU use. For the 501-class project, 240 warm requests took **0.58 s versus 2.02 s**
(3.47× faster), startup plus a forced build took **1.19 s versus 3.87 s**
(3.26× faster), and idle memory was **647 MiB versus 1,087 MiB** (40.5% lower).
At 31 classes, the warm request mix was 3.03× faster and idle memory was 48.8% lower.

## Which server fits your workflow?

jdtls-rust is a useful choice when startup time, interactive latency, or the cost
of running several editor workspaces matters. It serves the LSP connection and
project model in Rust and shares a Java compiler bridge between compatible
instances. It still requires a JDK and currently uses Unix domain sockets.

Eclipse JDT LS is the reference implementation for the behavior being ported.
Choose it when compatibility with an existing JDT LS setup takes priority over
the measured performance gains, particularly if your workflow relies on an
extension or refactoring that you have not verified against the port. Review
[compatibility status](PARITY_STATUS.md) before switching an established setup.

| What matters to you | What the comparison shows |
|---|---|
| Opening a workspace | The port starts and builds 3.3–5.8× faster in these projects. |
| Completion and navigation | The port has lower median and p95 latency for all six measured features. |
| Memory with several editor windows | The port uses 40–49% less idle PSS per fresh session; compatible instances can share the bridge. Multi-window savings were not measured. |
| Large dependency-heavy workspaces | Neither the small synthetic workload nor its headline ratios establishes performance here. |
| Existing JDT LS client and extensions | The port targets JDT LS 1.58.0 behavior; remaining differences need checking for your workflow. |

## Startup, throughput, and resources

| Measurement | 31 classes: Rust / Eclipse | 501 classes: Rust / Eclipse |
|---|---:|---:|
| Startup to ServiceReady | 0.50 / 2.60 s | 1.00 / 2.74 s |
| Startup + forced full build | 0.54 / 3.16 s | 1.19 / 3.87 s |
| Startup + build + first six requests | 0.76 / 6.05 s | 1.44 / 6.92 s |
| First completion | 24.4 / 164.0 ms | 41.8 / 159.8 ms |
| 240 warm requests, wall time | 0.46 / 1.38 s | 0.58 / 2.02 s |
| 240 warm requests, CPU | 1.98 / 5.54 CPU s | 2.42 / 7.63 CPU s |
| Idle total PSS | 556 / 1,087 MiB | 647 / 1,087 MiB |
| Total observed CPU | 14.1 / 34.6 CPU s | 20.1 / 46.2 CPU s |

All figures are medians across trials. Startup starts at process launch; the
first-six-requests row includes startup and the forced build. First completion
is timed after earlier hover and definition requests, so it is the first
completion in this request sequence, not an isolated completion on a cold JVM.

PSS apportions shared pages and includes **the Rust process plus its JVM bridge**.
CPU seconds likewise sum process CPU across the fresh session; they are not wall
seconds and can exceed elapsed time. Linux `/proc` sampling runs approximately
every 100 ms, includes helpers in the session, and excludes shutdown. Idle memory
is sampled two seconds after the edits. Short-lived CPU work and brief memory
peaks can be missed. These are approximate process-level resource measurements.

## Individual editor requests

Each cell is **median / p95 in milliseconds**, pooling the five trials. Lower is
better. Diagnostics pool both error introduction and error clearing, with
50 samples per server and size; each editor feature has 200 samples.

| Request | 31 classes: Rust | 31 classes: Eclipse | 501 classes: Rust | 501 classes: Eclipse |
|---|---:|---:|---:|---:|
| Hover | 1.77 / 2.36 | 4.91 / 7.71 | 1.76 / 2.36 | 4.42 / 7.51 |
| Definition | 1.06 / 1.61 | 2.53 / 4.11 | 1.06 / 1.52 | 2.05 / 4.71 |
| Prefix completion | 3.50 / 5.01 | 9.03 / 13.91 | 3.22 / 4.17 | 7.36 / 14.80 |
| Document symbols | 0.29 / 0.45 | 1.29 / 2.29 | 0.32 / 0.49 | 1.12 / 2.05 |
| Workspace symbols | 0.48 / 0.73 | 2.14 / 3.77 | 2.43 / 2.91 | 4.75 / 8.40 |
| References | 3.60 / 5.57 | 12.47 / 23.34 | 5.19 / 7.57 | 23.70 / 44.32 |
| Edit → diagnostics | 37.32 / 44.61 | 464.45 / 512.34 | 149.66 / 212.86 | 499.85 / 519.93 |

At 501 classes, warm hover is 2.51× faster, definition 1.93×, prefix completion
2.29×, and references 4.57×. All six editor features also have lower p95 latency
in this workload. The request mix weights each feature equally; it is not a
universal editor responsiveness score.

The diagnostic median includes repeated edits after the initial debounce has
adapted. In the post-edit runs, the **first edit** was much closer: approximately
429 versus 522 ms at 31 classes and 499 versus 525 ms at 501. Both servers wait
about 400 ms before checking that first edit. The 37 ms small-project median
should not be read as a promise for the first keystroke in a new document.

## Requests after edits and equal heap limits

Each cell is **median / p95 in milliseconds**, from three paired trials. Each
feature has 30 post-edit samples per server and project size. Both Java processes
use `-Xms256m -Xmx2G`.

| Request, 501 classes | Rust | Eclipse | Rust, ahead disabled | Eclipse control |
|---|---:|---:|---:|---:|
| Hover | 1.20 / 1.68 | 3.42 / 4.79 | 1.98 / 2.24 | 3.44 / 4.91 |
| Definition | 0.82 / 1.20 | 1.55 / 7.30 | 1.09 / 1.63 | 1.68 / 3.64 |
| Prefix completion | 3.06 / 4.21 | 5.87 / 8.66 | 3.11 / 4.68 | 5.99 / 8.93 |
| Document symbols | 0.32 / 0.40 | 0.87 / 1.62 | 0.33 / 0.57 | 0.89 / 1.69 |
| Workspace symbols | 2.86 / 3.48 | 4.11 / 6.15 | 3.05 / 4.26 | 4.14 / 7.04 |
| References | 5.48 / 10.10 | 21.13 / 41.62 | 5.11 / 10.57 | 22.08 / 39.03 |

The port can recompute the last hover and definition of a file while compiling
an edit. The standard post-edit workload asks about the same position every
time, so those rows benefit from that preparation. The `ahead disabled` run uses
`JDTLS_BRIDGE_NO_AHEAD=1`; its hover and definition stay faster than upstream.
The Eclipse control column comes from the separately paired run for that switch.
This controls proactive answer preparation, rather than modeling arbitrary new
cursor positions.

Editors can ask for completion before diagnostics arrive. Separate measurements
of requests sent immediately with a new edit found **3.30–3.46 versus
3.78–3.83 ms** for completion and **2.28–2.40 versus 2.45–2.62 ms** for hover at
501 classes. The advantage at that point is smaller than after diagnostics.
Those measurements used three sessions of 30 edits with a 0.3 s pause between
edits, discarding the first three samples of each session.

The post-edit table alternates between two texts. A separate workload that
produced unseen content on every edit also favored the port: at 501 classes,
method-body edit medians were **2.42 versus 4.82 ms** for completion and
**5.89 versus 17.55 ms** for references. Changing declarations gave similar
results. That workload used 40 edits per trial, discarding the first five.

## Trade-offs and limits

- **Background warm-up uses CPU.** Idle drills prepare JVM code paths, including
  simulated edits. Some work is brought forward into the first idle seconds;
  requests during JVM compilation can still be slower than later requests.
- **Idle memory is not worst-case memory.** A separate JDK-wide references probe
  resolving four batches at once reached approximately 7–8 GB of bridge RSS
  under default heap sizing, versus 3.6–4.6 GB for sequential batches. A 2 GiB
  heap kept sampled RSS near 2.7–2.8 GB in a separate test. Java heap limits do
  not cap total process RSS. `JDTLS_BRIDGE_SEARCH_THREADS=1` requests sequential
  batches; `JDTLS_BRIDGE_JVM_OPTIONS` can constrain the bridge heap.
- **Broad library searches remain substantial.** A final probe returning about
  80,500 JDK references took 24.4–25.2 s for the first search versus Eclipse's
  27.9–28.6 s, and 14.5–16.2 s for repeats versus 16.2–16.8 s. These came from
  separate harness probes of the final binary, not the synthetic request tables.
- **Performance does not establish full parity.** Paired benchmark first
  responses and diagnostic updates matched; warm requests check stable semantic
  output, and post-edit responses also matched. The driver normalizes ordering
  for definition, references, and workspace symbols. Its prefix completion
  target returns one candidate and does not cover every completion behavior.
  Known broader compatibility gaps remain in [parity status](PARITY_STATUS.md).
- **Scope is limited.** This is a sequential single-client workload on small
  synthetic projects and a shared developer machine. No CPU pinning, OS cache
  flush, forced GC, or hours-long workload was used. It does not measure real
  dependency-heavy builds, a previously indexed Eclipse workspace, many clients,
  or an already-shared bridge. Absolute timings varied by roughly 10–30% with
  machine state.

## How the numbers were measured

The comparison used Eclipse JDT LS **1.58.0** (core bundle
`1.58.0.202604151538`) and an optimized Rust build on Linux x86-64, an AMD
Ryzen 9 7945HX with 16 cores / 32 logical CPUs, approximately 31 GiB RAM, and
**Temurin 25.0.4.1+1** for both servers.

The two synthetic Eclipse Java projects have 31 classes / 246 source lines and
501 classes / 4,006 source lines. They include documented methods and cross-file
references, with no external libraries or Maven/Gradle imports. Each session uses
fresh project copies, metadata, and bridge processes; server order alternates.
Filesystem caches remain warm.

Default-launch numbers use five paired trials per size. After startup and a
forced full build, six first requests and five warm-up cycles precede 40 timed
cycles of six sequential requests: 200 samples per feature across five trials.
Ten edits per trial introduce and clear an undefined method. Diagnostic latency
includes debounce and scheduling. Post-edit controls use three paired trials,
five timed cycles, and ten edits per trial.

The default upstream heap is `-Xms256m -Xmx2G`; the port uses its default bridge
heap sizing, with a maximum of approximately a quarter of host RAM. The bridge
also uses `-XX:MetaspaceSize=128m` and caps JIT compiler threads at four on this
host. The post-edit controls set `-Xms256m -Xmx2G` for both Java processes.

The [result snapshot](benchmarks/2026-10-12.json) preserves the October 12
statistics, trial counts, response comparisons, and binary hashes. The default
tables precede final warm-up and library-search adjustments, whose affected
paths were measured separately. A warm-up follow-up found similar request
latencies and approximately 2.3 additional CPU seconds per session at 31 classes;
the complete default benchmark was not repeated on that final binary. CPU totals
above describe the recorded binary. The snapshot identifies a dirty working tree,
so its base revision alone does not reproduce that binary.

## Run the comparison on your machine

Use Linux, Python 3, Rust, Maven, and a JDK. Install the Eclipse JDT LS 1.58.0
reference distribution under `.oracle/jdtls-1.58.0/` as described in the
[porting guide](PORTING.md), then build the port and run:

```sh
export JAVA_HOME=/path/to/jdk-25
export PATH="$JAVA_HOME/bin:$PATH"
cargo build --release

python3 scripts/benchmark-lsp.py --output benchmark-results/new-default \
  --java-home "$JAVA_HOME" --sizes 30 500 --trials 5 --requests 40 --edits 10

python3 scripts/benchmark-lsp.py --output benchmark-results/new-post-edit \
  --java-home "$JAVA_HOME" --sizes 30 500 --trials 3 --requests 5 --edits 10 \
  --jvm-options='-Xms256m -Xmx2G' --post-edit-features

JDTLS_BRIDGE_NO_AHEAD=1 python3 scripts/benchmark-lsp.py \
  --output benchmark-results/new-post-edit-no-ahead \
  --java-home "$JAVA_HOME" --sizes 30 500 --trials 3 --requests 5 --edits 10 \
  --jvm-options='-Xms256m -Xmx2G' --post-edit-features

python3 scripts/benchmark-edits.py --java-home "$JAVA_HOME" \
  --sizes 30 500 --edits 40 --trials 3
```

`--sizes 30 500` creates the helper classes plus one entry-point class. The main
driver writes summary statistics, metadata, per-trial LSP responses, and process
telemetry under the output directory. The unseen-edit driver prints its results.
Avoid concurrent builds or test runs while measuring. Raw output and older dated
reports are kept locally and ignored by Git.
