//! ry language server. Publishes the diagnostics `ry check` produces and
//! offers inlay hints and suppression quick fixes. It has no navigation
//! features. The transport and request dispatch live in the private
//! `server` module, request handling in `backend`.
//!
//! The protocol uses stdout for JSON-RPC framing, so log output on stdout
//! corrupts the stream. The CLI routes all `tracing` output to stderr
//! before it calls [`run`].

/// Test-only scheduling gates. Production code parks at a [`Seam`] only
/// after a test armed it; an unarmed seam is a single atomic swap.
///
/// Gates belong to the thread that started the server: every thread the
/// server spawns inherits them, so a test's server shares the test's gates
/// while parallel tests stay isolated. Compiled only under the `test-util`
/// feature.
#[cfg(feature = "test-util")]
pub mod test_seam {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, PoisonError};
    use std::time::Duration;

    /// A point where production code can be parked or observed.
    #[derive(Clone, Copy, Debug)]
    pub enum Seam {
        /// `parsed_file` after reading text/version/tree, before parsing.
        Parse,
        /// One-shot signal after a `didChange` was applied and queued.
        DidChange,
        /// The index writer's full scan, between its walk and its install.
        Scan,
    }

    /// How long a test waits for the server to reach a seam.
    const WAIT_LIMIT: Duration = Duration::from_secs(30);

    /// A single stored wake-up, like a semaphore capped at one permit.
    #[derive(Default)]
    struct Signal {
        permit: Mutex<bool>,
        ready: Condvar,
    }

    impl Signal {
        fn notify(&self) {
            *self.permit.lock().unwrap_or_else(PoisonError::into_inner) = true;
            self.ready.notify_one();
        }

        fn wait(&self, limit: Option<Duration>) -> bool {
            let permit = self.permit.lock().unwrap_or_else(PoisonError::into_inner);
            let mut permit = match limit {
                Some(limit) => {
                    self.ready
                        .wait_timeout_while(permit, limit, |permit| !*permit)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self
                    .ready
                    .wait_while(permit, |permit| !*permit)
                    .unwrap_or_else(PoisonError::into_inner),
            };
            std::mem::replace(&mut *permit, false)
        }
    }

    #[derive(Default)]
    struct Gate {
        armed: AtomicBool,
        arrived: Signal,
        release: Signal,
        landed: Signal,
    }

    /// The gates of one server and the test driving it.
    #[derive(Clone, Default)]
    pub struct Gates(Arc<[Gate; 3]>);

    thread_local! {
        static GATES: std::cell::RefCell<Gates> = Default::default();
    }

    /// The calling thread's gates, for a thread it spawns.
    pub(crate) fn current() -> Gates {
        GATES.with(|gates| gates.borrow().clone())
    }

    /// Share `gates` with the calling thread.
    pub(crate) fn adopt(gates: Gates) {
        GATES.with(|current| *current.borrow_mut() = gates);
    }

    fn gate<T>(seam: Seam, f: impl FnOnce(&Gate) -> T) -> T {
        GATES.with(|gates| f(&gates.borrow().0[seam as usize]))
    }

    /// Arm `seam`; the next production arrival consumes the arm.
    pub fn arm(seam: Seam) {
        gate(seam, |gate| gate.armed.store(true, Ordering::Release));
    }

    /// Wait until an armed seam parked its caller. Panics after 30s.
    pub fn wait_arrived(seam: Seam) {
        assert!(
            arrived_within(seam, WAIT_LIMIT),
            "{seam:?} was never reached"
        );
    }

    /// Whether an armed seam parked its caller within `limit`.
    pub fn arrived_within(seam: Seam, limit: Duration) -> bool {
        gate(seam, |gate| gate.arrived.wait(Some(limit)))
    }

    /// Resume the caller parked at `seam`.
    pub fn release(seam: Seam) {
        gate(seam, |gate| gate.release.notify());
    }

    /// Wait until the parked caller resumed past its decision point, or
    /// until a one-shot signal seam fired. Panics after 30s.
    pub fn wait_landed(seam: Seam) {
        let landed = gate(seam, |gate| gate.landed.wait(Some(WAIT_LIMIT)));
        assert!(landed, "{seam:?} never landed");
    }

    /// Park at `seam` when armed. Returns whether the caller parked.
    pub(crate) fn pause(seam: Seam) -> bool {
        let gates = current();
        let gate = &gates.0[seam as usize];
        if gate.armed.swap(false, Ordering::AcqRel) {
            gate.arrived.notify();
            gate.release.wait(None);
            return true;
        }
        false
    }

    /// Report that a caller parked at `seam` made its decision.
    pub(crate) fn landed(seam: Seam) {
        gate(seam, |gate| gate.landed.notify());
    }

    /// Fire a one-shot signal seam when armed.
    pub(crate) fn signal(seam: Seam) {
        gate(seam, |gate| {
            if gate.armed.swap(false, Ordering::AcqRel) {
                gate.landed.notify();
            }
        });
    }
}

mod backend;
mod diagnostics;
mod hints;
mod index;
mod positions;
mod server;
mod settings;

use std::io::{Read, Write};
use std::process::ExitCode;

/// Serve the protocol over stdin and stdout. The caller must route
/// `tracing` output to stderr first.
pub fn run() -> ExitCode {
    run_with(std::io::stdin(), std::io::stdout())
}

/// Serve the protocol over caller-provided streams. Integration tests use
/// pipes instead of a subprocess.
///
/// Returns once the client sends `exit` or closes the input stream. Per the
/// LSP spec, `exit` without a prior `shutdown` is a failure.
pub fn run_with(
    reader: impl Read + Send + 'static,
    writer: impl Write + Send + 'static,
) -> ExitCode {
    server::serve(reader, writer)
}

/// [`run_with`] on a new thread. Under `test-util` the server shares the
/// calling thread's test seams.
pub fn spawn_with(
    reader: impl Read + Send + 'static,
    writer: impl Write + Send + 'static,
) -> std::thread::JoinHandle<ExitCode> {
    server::spawn("ry-lsp-main", move || run_with(reader, writer))
}

/// The analysis session the server builds for a workspace folder at `root`
/// with the editor's per-folder `settings` (camelCase JSON, as the client
/// sends them). Lets tests compare it with the session `ry check` builds.
#[cfg(feature = "test-util")]
pub fn folder_session(
    root: &std::path::Path,
    settings: serde_json::Value,
) -> ry_workspace::AnalysisSession {
    let settings = serde_json::from_value(settings).expect("valid folder settings");
    backend::FolderAnalysisContext::load(root.to_path_buf(), settings, None).session
}

#[cfg(test)]
mod tests;
