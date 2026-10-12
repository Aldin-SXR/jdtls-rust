//! Optional timing trace: `JDTLS_PERF_TRACE=<file>` appends one line per LSP
//! message, bridge call and context build (microseconds since server start).
//! The bridge daemon writes its own lines to `<file>.bridge`.

use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

struct Trace {
    file: Mutex<std::fs::File>,
    start: Instant,
}

fn trace() -> Option<&'static Trace> {
    static TRACE: OnceLock<Option<Trace>> = OnceLock::new();
    TRACE
        .get_or_init(|| {
            let path = std::env::var_os("JDTLS_PERF_TRACE")?;
            let file = std::fs::OpenOptions::new().create(true).append(true).open(path).ok()?;
            Some(Trace { file: Mutex::new(file), start: Instant::now() })
        })
        .as_ref()
}

pub fn enabled() -> bool {
    trace().is_some()
}

/// Append `kind name took=<µs> detail`, timed from `started`.
pub fn record(kind: &str, name: &str, started: Instant, detail: &str) {
    let Some(trace) = trace() else { return };
    let now = Instant::now();
    let line = format!(
        "{:>10} {kind} {name} took={} {detail}\n",
        now.duration_since(trace.start).as_micros(),
        now.duration_since(started).as_micros(),
    );
    if let Ok(mut file) = trace.file.lock() {
        let _ = file.write_all(line.as_bytes());
    }
}

/// Microseconds since the Unix epoch, to line events up with the bridge's trace.
pub fn epoch_micros() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros())
}

/// Append a free-form line (only when tracing).
pub fn note(text: &str) {
    let Some(trace) = trace() else { return };
    let line = format!("{:>10} {text}\n", trace.start.elapsed().as_micros());
    if let Ok(mut file) = trace.file.lock() {
        let _ = file.write_all(line.as_bytes());
    }
}
