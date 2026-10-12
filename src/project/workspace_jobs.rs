//! Workspace jobs and reentrant project/resource scheduling rules.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

#[derive(Debug, Default)]
struct Rules {
    held: Mutex<HashMap<PathBuf, (ThreadId, usize)>>,
    changed: Condvar,
}

#[derive(Debug, Clone, Default)]
pub struct WorkspaceJobs {
    rules: Arc<Rules>,
}

struct RuleGuard {
    rules: Arc<Rules>,
    path: PathBuf,
}

impl Drop for RuleGuard {
    fn drop(&mut self) {
        let mut held = self
            .rules
            .held
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (_, depth) = held.get_mut(&self.path).unwrap();
        *depth -= 1;
        if *depth == 0 {
            held.remove(&self.path);
            self.rules.changed.notify_all();
        }
    }
}

impl WorkspaceJobs {
    /// A project's rule covers all its descendants. The owning thread can
    /// reacquire it while resolving links inside an already scheduled job.
    pub fn with_rule<T>(&self, path: &Path, operation: impl FnOnce() -> T) -> T {
        let owner = std::thread::current().id();
        let mut held = self
            .rules
            .held
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while held.iter().any(|(other, (thread, _))| {
            *thread != owner && (path.starts_with(other) || other.starts_with(path))
        }) {
            held = self
                .rules
                .changed
                .wait(held)
                .unwrap_or_else(|error| error.into_inner());
        }
        let entry = held.entry(path.to_owned()).or_insert((owner, 0));
        entry.1 += 1;
        drop(held);
        let _guard = RuleGuard {
            rules: Arc::clone(&self.rules),
            path: path.to_owned(),
        };
        operation()
    }

    pub fn schedule<T: Send + 'static>(
        &self,
        name: &str,
        rule: PathBuf,
        operation: impl FnOnce() -> T + Send + 'static,
    ) -> std::io::Result<WorkspaceJob<T>> {
        let jobs = self.clone();
        let (send, result) = mpsc::channel();
        std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                let status = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    jobs.with_rule(&rule, operation)
                }))
                .map_err(|error| {
                    let message = error
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| error.downcast_ref::<&str>().copied())
                        .unwrap_or("workspace job panicked");
                    message.to_owned()
                });
                let _ = send.send(status);
            })?;
        Ok(WorkspaceJob { result })
    }
}

pub struct WorkspaceJob<T> {
    result: mpsc::Receiver<Result<T, String>>,
}

impl<T> WorkspaceJob<T> {
    pub fn join(&self, timeout: Duration) -> Result<T, String> {
        self.result
            .recv_timeout(timeout)
            .map_err(|error| error.to_string())?
    }
}
