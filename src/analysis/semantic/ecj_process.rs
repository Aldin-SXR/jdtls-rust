//! Manages the connection to the shared ecj-bridge daemon process.
//!
//! The bridge runs as a singleton daemon and communicates over a Unix socket.
//! Multiple LSP server instances share one JVM by each connecting to the same
//! socket path.  The protocol is unchanged: newline-delimited JSON with numeric
//! request IDs for multiplexing.

use super::protocol::{BridgeRequest, BridgeResponse};
use anyhow::{anyhow, Context, Result};
use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{oneshot, Mutex};
use tracing::{debug, error, info, warn};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// A pending request waiting for a response from the bridge.
type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<BridgeResponse>>>>;

/// Handle to the ecj-bridge daemon connection.
/// All send operations are serialized through an internal mutex so this
/// can be cheaply cloned and shared across async tasks.
#[derive(Clone)]
pub struct EcjProcess {
    inner: Arc<Mutex<EcjInner>>,
}

struct EcjInner {
    writer: tokio::io::WriteHalf<UnixStream>,
    pending: PendingMap,
    /// Source sets this connection's bridge end already holds.
    sync: super::source_files::SyncState,
}

/// `JDTLS_BRIDGE_FULL_FILES` sends every source set whole (the protocol before
/// source sets were shared), for comparison and as a fallback.
fn full_files() -> bool {
    static FULL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FULL.get_or_init(|| std::env::var_os("JDTLS_BRIDGE_FULL_FILES").is_some())
}

/// The release the bundled Eclipse compiler libraries are built for.
const REQUIRED_JAVA: u32 = 25;

/// The feature release `java -version` reports.
async fn java_release(java: &str) -> Option<u32> {
    let output = Command::new(java).arg("-version").output().ok()?;
    let text = String::from_utf8_lossy(&output.stderr);
    let version = text.split("version \"").nth(1)?;
    let version = version.strip_prefix("1.").unwrap_or(version);
    version.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

impl EcjProcess {
    /// Connect to an already-running bridge, or start one if the socket does
    /// not exist yet.  Safe to call from multiple Rust instances concurrently:
    /// if two instances both fail to connect and both spawn a Java process,
    /// one Java process will fail to bind the socket and exit, and both Rust
    /// instances will connect to whichever Java process won the bind race.
    pub async fn ensure_started(
        jar_path: &Path,
        java_binary: &str,
        socket_path: &Path,
        lombok: Option<&Path>,
    ) -> Result<Self> {
        // 1. Fast path — bridge is already running.
        if let Ok(stream) = UnixStream::connect(socket_path).await {
            info!("Connected to existing ecj-bridge at {}", socket_path.display());
            return Ok(Self::from_stream(stream));
        }

        // 2. Spawn the bridge daemon.  We deliberately do NOT hold a Child
        //    handle — the bridge runs independently and survives this process.
        info!(
            "Starting ecj-bridge daemon: {} -jar {} --socket {}",
            java_binary,
            jar_path.display(),
            socket_path.display()
        );
        // `JDTLS_BRIDGE_JVM_OPTIONS`: extra JVM options for the bridge daemon only.
        let jvm_options = std::env::var("JDTLS_BRIDGE_JVM_OPTIONS").unwrap_or_default();
        // A JVM starts 12 or 15 compiler threads on 16 or more processors, 4 at most
        // on fewer. The bridge fills their queue in the first seconds of a session,
        // and that many threads at once take the processors and the queue's lock from
        // the requests running beside them, and twice the CPU time of the session.
        let many_processors = std::thread::available_parallelism().is_ok_and(|count| count.get() >= 16);
        let mut child = Command::new(java_binary)
            .args(crate::embedded_jar::agents(lombok))
            // A JVM collects once its class metadata first passes 21 MB, which the
            // bridge does 0.8 s after it starts: 12 ms stopped, next to the first
            // requests of a session. The classes it has loaded by then stay loaded.
            .arg("-XX:MetaspaceSize=128m")
            .args(many_processors.then_some("-XX:CICompilerCount=4"))
            .args(jvm_options.split_whitespace())
            .args([
                "-jar",
                jar_path.to_str().context("JAR path not valid UTF-8")?,
                "--socket",
                socket_path.to_str().context("socket path not valid UTF-8")?,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| {
                format!("failed to spawn ecj-bridge with java binary '{java_binary}'")
            })?;

        // Reap the child in a background thread so it never becomes a zombie.
        let exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let exit = Arc::clone(&exited);
        std::thread::spawn(move || {
            let _ = child.wait();
            exit.store(true, std::sync::atomic::Ordering::SeqCst);
        });

        // 3. Poll until the socket is ready (up to 30 s): often at first, a JVM
        //    binds its socket within a fraction of a second and every request
        //    of the session waits for this connection.
        let started = std::time::Instant::now();
        let mut exited_at = None;
        while started.elapsed() < Duration::from_secs(30) {
            let pause = if started.elapsed() < Duration::from_secs(2) { 5 } else { 100 };
            tokio::time::sleep(Duration::from_millis(pause)).await;
            if let Ok(stream) = UnixStream::connect(socket_path).await {
                info!("ecj-bridge ready after ~{}ms", started.elapsed().as_millis());
                return Ok(Self::from_stream(stream));
            }
            // It may have lost the race for the socket; otherwise it failed.
            if exited.load(std::sync::atomic::Ordering::SeqCst)
                && exited_at.get_or_insert_with(std::time::Instant::now).elapsed() > Duration::from_secs(3)
            {
                if let Some(version) = java_release(java_binary).await.filter(|version| *version < REQUIRED_JAVA) {
                    return Err(anyhow!("the server needs Java {REQUIRED_JAVA} or newer to run, but '{java_binary}' is Java {version}. \
                        Set JAVA_HOME to a JDK {REQUIRED_JAVA}; projects can keep using older JDKs through java.configuration.runtimes"));
                }
                return Err(anyhow!("ecj-bridge exited before it created its socket"));
            }
        }

        Err(anyhow!(
            "ecj-bridge did not create socket at '{}' within 30 s",
            socket_path.display()
        ))
    }

    fn from_stream(stream: UnixStream) -> Self {
        let (read_half, write_half) = tokio::io::split(stream);
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let pending_clone = Arc::clone(&pending);

        tokio::spawn(async move {
            reader_loop(read_half, pending_clone).await;
        });

        Self {
            inner: Arc::new(Mutex::new(EcjInner {
                writer: write_half,
                pending,
                sync: Default::default(),
            })),
        }
    }

    /// Send a request to the bridge and await its response.
    pub async fn send(&self, req: BridgeRequest) -> Result<BridgeResponse> {
        let response = self.send_once(&req).await?;
        if let BridgeResponse::Error { message, .. } = &response {
            // The two ends disagree about the source sets the bridge holds
            // (it never parsed a message that announced one): start over.
            if message.contains("unknown source set") {
                warn!("ecj-bridge lost a source set; sending the sources again");
                self.inner.lock().await.sync.reset();
                return self.send_once(&req).await;
            }
        }
        Ok(response)
    }

    async fn send_once(&self, req: &BridgeRequest) -> Result<BridgeResponse> {
        let id = match req {
            BridgeRequest::Compile { id, .. }
            | BridgeRequest::Complete { id, .. }
            | BridgeRequest::CodeAssist { id, .. }
            | BridgeRequest::HoverInfo { id, .. }
            | BridgeRequest::ExtractJarEntry { id, .. }
            | BridgeRequest::ReadJarEntry { id, .. }
            | BridgeRequest::Navigate { id, .. }
            | BridgeRequest::FindReferences { id, .. }
            | BridgeRequest::CodeAction { id, .. }
            | BridgeRequest::SignatureHelpData { id, .. }
            | BridgeRequest::RenameTarget { id, .. }
            | BridgeRequest::RenameOccurrences { id, .. }
            | BridgeRequest::OrganizeImports { id, .. }
            | BridgeRequest::Format { id, .. }
            | BridgeRequest::InlayHints { id, .. }
            | BridgeRequest::CodeLens { id, .. }
            | BridgeRequest::TypeHierarchyPrepare { id, .. }
            | BridgeRequest::TypeHierarchySupertypes { id, .. }
            | BridgeRequest::TypeHierarchySubtypes { id, .. }
            | BridgeRequest::CallHierarchyPrepare { id, .. }
            | BridgeRequest::CallHierarchyIncoming { id, .. }
            | BridgeRequest::CallHierarchyOutgoing { id, .. }
            | BridgeRequest::NavData { id, .. }
            | BridgeRequest::ClassFileContents { id, .. }
            | BridgeRequest::ClassFileInfo { id, .. }
            | BridgeRequest::AstBindings { id, .. }
            | BridgeRequest::SemanticSearch { id, .. }
            | BridgeRequest::SemanticAst { id, .. }
            | BridgeRequest::FormatBatch { id, .. }
            | BridgeRequest::CompiledClasses { id, .. }
            | BridgeRequest::ReferencedModules { id, .. }
            | BridgeRequest::Shutdown { id } => *id,
        };

        let (tx, rx) = oneshot::channel();
        let started = std::time::Instant::now();
        let traced;

        {
            let mut inner = self.inner.lock().await;
            inner.pending.lock().await.insert(id, tx);

            let mut line = if full_files() { serde_json::to_string(req) } else { inner.sync.serialize(req) }
                .context("serialize bridge request")?;
            traced = crate::perf_trace::enabled().then(|| {
                let method = line.split("\"method\":\"").nth(1).and_then(|rest| rest.split('"').next()).unwrap_or("?");
                let op = line.rsplit("\"op\":\"").next().filter(|_| line.contains("\"op\":\"")).and_then(|rest| rest.split('"').next()).unwrap_or("");
                (format!("{method}:{op}"), format!("bytes={} serialize={}", line.len(), started.elapsed().as_micros()))
            });
            debug!(id, "→ ecj-bridge: {}", &line[..line.len().min(200)]);

            // One write for the line and its terminator: the bridge's reader is
            // woken by the first bytes, and a terminator that arrives separately
            // wakes it a second time.
            line.push('\n');
            let write_result = async {
                inner.writer.write_all(line.as_bytes()).await?;
                inner.writer.flush().await
            }
            .await;

            if let Err(err) = write_result {
                inner.pending.lock().await.remove(&id);
                return Err(err.into());
            }
            if traced.is_some() {
                crate::perf_trace::note(&format!("  wire id={id} written={}", crate::perf_trace::epoch_micros()));
            }
        }

        let response = rx.await
            .map_err(|_| anyhow!("ecj-bridge connection closed before responding to id={id}"));
        if let Some((name, detail)) = traced {
            crate::perf_trace::record("bridge", &name, started, &format!("id={id} {detail} resumed={}", crate::perf_trace::epoch_micros()));
        }
        response
    }

    /// Send a graceful shutdown to the bridge connection.
    /// The bridge daemon itself remains running for other connected clients.
    /// Close the connection; the daemon exits once it has been idle.
    pub async fn disconnect(&self) {
        let _ = tokio::io::AsyncWriteExt::shutdown(&mut self.inner.lock().await.writer).await;
    }

    pub async fn shutdown(&self) {
        let id = next_id();
        let _ = self.send(BridgeRequest::Shutdown { id }).await;
    }
}

async fn reader_loop(
    read_half: tokio::io::ReadHalf<UnixStream>,
    pending: PendingMap,
) {
    // Large enough to take what the bridge writes at a time (see its `Main`).
    let mut reader = BufReader::with_capacity(1 << 17, read_half);
    let mut line = String::new();

    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) => break, // EOF / connection closed
            Err(e) => {
                error!("ecj-bridge read error: {e}");
                break;
            }
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                debug!("← ecj-bridge: {}", &trimmed[..trimmed.len().min(200)]);
                let received = crate::perf_trace::enabled().then(crate::perf_trace::epoch_micros);
                match super::protocol::NavDataAnswer::read(trimmed)
                    .unwrap_or_else(|| serde_json::from_str::<BridgeResponse>(trimmed))
                {
                    Err(e) => {
                        warn!("Failed to parse ecj-bridge response: {e}\n{trimmed}");
                        // Fail the request, or its caller waits forever.
                        let id = serde_json::from_str::<serde_json::Value>(trimmed).ok().and_then(|v| v["id"].as_u64());
                        if let Some(id) = id {
                            if let Some(tx) = pending.lock().await.remove(&id) {
                                let _ = tx.send(BridgeResponse::Error { id, message: format!("unreadable ecj-bridge response: {e}") });
                            }
                        }
                    }
                    Ok(resp) => {
                        let id = resp.id();
                        if let Some(received) = received {
                            crate::perf_trace::note(&format!("  wire id={id} received={received} parsed={}", crate::perf_trace::epoch_micros()));
                        }
                        if let Some(tx) = pending.lock().await.remove(&id) {
                            let _ = tx.send(resp);
                        } else {
                            warn!("ecj-bridge response id={id} has no pending waiter");
                        }
                    }
                }
            }
        }
    }

    pending.lock().await.clear();
    warn!("ecj-bridge connection closed");
}
