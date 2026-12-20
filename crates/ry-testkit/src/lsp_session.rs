use crate::JsonRpcClient;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::time::Instant;

struct RoutedMessage {
    sequence: u64,
    value: Value,
}

/// A publication checkpoint with the first target notification's receipt
/// instant kept separate from the later multi-URI drain.
pub struct QuiescedDiagnostics {
    pub first: Value,
    pub first_received_at: Instant,
    pub publications: std::collections::BTreeMap<String, Vec<Value>>,
}

/// Wall-clock budget for one routed JSON-RPC receive wait — a request
/// response, an awaited publication, or a server-initiated request.
///
/// The budget bounds only failure latency, never success latency: every
/// wait is event-driven and returns the moment the sought message
/// arrives (~0.4s unloaded for the disk-index-dependent publications),
/// so it is sized for the worst case rather than the typical one — a
/// cold CI runner executing the whole workspace suite in parallel can
/// starve the background disk-index work between a watched event and
/// its republish well past the old 5s budget (#551). Set
/// `RY_TESTKIT_RPC_TIMEOUT_SECS=<positive integer>` to override the
/// 30s default; an unset variable is silent, while a set-but-invalid
/// one (unparseable or non-positive) prints a warning before falling
/// back to the default, so a mistyped override is observable. The read
/// is cached for the process lifetime.
pub fn rpc_receive_timeout() -> std::time::Duration {
    /// The fallback when `RY_TESTKIT_RPC_TIMEOUT_SECS` is unset or
    /// invalid; named so the three fallback paths (and the warnings
    /// beside them) cannot drift apart if the default ever changes.
    const DEFAULT_RPC_RECEIVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
    static TIMEOUT: std::sync::OnceLock<std::time::Duration> = std::sync::OnceLock::new();
    *TIMEOUT.get_or_init(|| {
        let raw = match std::env::var("RY_TESTKIT_RPC_TIMEOUT_SECS") {
            Ok(raw) => raw,
            Err(std::env::VarError::NotPresent) => {
                return DEFAULT_RPC_RECEIVE_TIMEOUT;
            }
            Err(std::env::VarError::NotUnicode(raw)) => {
                eprintln!(
                    "ry-testkit: ignoring non-UTF-8 RY_TESTKIT_RPC_TIMEOUT_SECS={raw:?}; \
                     using the {:?} default",
                    DEFAULT_RPC_RECEIVE_TIMEOUT
                );
                return DEFAULT_RPC_RECEIVE_TIMEOUT;
            }
        };
        match raw.parse::<u64>() {
            Ok(secs) if secs > 0 => std::time::Duration::from_secs(secs),
            _ => {
                eprintln!(
                    "ry-testkit: ignoring invalid RY_TESTKIT_RPC_TIMEOUT_SECS={raw:?}; \
                     using the {:?} default",
                    DEFAULT_RPC_RECEIVE_TIMEOUT
                );
                DEFAULT_RPC_RECEIVE_TIMEOUT
            }
        }
    })
}

/// Stateful, protocol-only LSP client for production-path integration tests.
///
/// Unlike `JsonRpcClient::receive_until`, this router retains messages
/// interleaved before the sought response/publication. Every routed wait
/// (response, publication, or server-initiated request) is bounded by
/// [`rpc_receive_timeout`]; the quiesce drain additionally enforces its
/// own fixed idle/hard deadline, a deliberate settle bound rather than
/// a starvation budget. Crate-specific tests
/// own the server launcher so this testkit never depends on a production LSP.
pub struct LspSession {
    client: JsonRpcClient,
    pending: VecDeque<RoutedMessage>,
    sequence: u64,
}

impl LspSession {
    pub fn new(
        reader: impl std::io::Read + Send + 'static,
        writer: impl std::io::Write + Send + 'static,
    ) -> Self {
        Self {
            client: JsonRpcClient::new(reader, writer),
            pending: VecDeque::new(),
            sequence: 0,
        }
    }

    pub fn initialize(&mut self, root: &Path) -> io::Result<Value> {
        let root_uri = file_uri(root)?;
        let result = self.request(
            "initialize",
            json!({
                "processId": null,
                "rootUri": root_uri,
                "capabilities": {},
                "workspaceFolders": [{"uri": root_uri, "name": "fixture"}]
            }),
        )?;
        self.notify("initialized", json!({}))?;
        Ok(result)
    }

    /// Initialize the server with a custom client-capabilities object, then
    /// send `initialized`. Used by tests that must advertise a capability
    /// the default [`initialize`](Self::initialize) does not (e.g.
    /// `workspace.configuration` pull).
    pub fn initialize_with_capabilities(
        &mut self,
        root: &Path,
        capabilities: Value,
    ) -> io::Result<Value> {
        let root_uri = file_uri(root)?;
        let result = self.request(
            "initialize",
            json!({
                "processId": null,
                "rootUri": root_uri,
                "capabilities": capabilities,
                "workspaceFolders": [{"uri": root_uri, "name": "fixture"}]
            }),
        )?;
        self.notify("initialized", json!({}))?;
        Ok(result)
    }

    /// Await a server-initiated request (one carrying both `id` and
    /// `method`) matching `method`, then reply with `result`.
    ///
    /// Server-initiated requests such as `workspace/configuration` arrive
    /// while the client is driving the session — e.g. during `initialized`
    /// or after a `workspace/didChangeConfiguration` notification on a pull
    /// client. This lets a test answer them with a scripted response so the
    /// server unblocks and proceeds (without it, a pull-config server stalls
    /// in the handler awaiting the reply).
    pub fn respond_to_request(&mut self, method: &str, result: Value) -> io::Result<Value> {
        self.respond_to_request_after(0, method, result)
    }

    /// [`Self::respond_to_request`] for the first matching request received
    /// after `mark` (from [`Self::publication_mark`]).
    pub fn respond_to_request_after(
        &mut self,
        mark: u64,
        method: &str,
        result: Value,
    ) -> io::Result<Value> {
        let request = self.server_request_after(mark, method)?;
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        self.client.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }))?;
        Ok(request)
    }

    /// Await a server-initiated request matching `method` received after
    /// `mark`, without answering it.
    pub fn server_request_after(&mut self, mark: u64, method: &str) -> io::Result<Value> {
        self.receive_matching(mark.saturating_add(1), |message| {
            message.get("method").and_then(Value::as_str) == Some(method)
                && message.get("id").is_some()
        })
    }

    pub fn request(&mut self, method: &str, params: Value) -> io::Result<Value> {
        let id = self.client.request(method, params)?;
        self.response(method, id)
    }

    /// Send a request whose method takes NO params and await its
    /// response. Distinct from [`Self::request`] with `Value::Null`: this
    /// omits the `params` field entirely, the JSON-RPC absent form.
    /// Non-matching messages received while awaiting the response are
    /// retained, so publications are not lost across the rendezvous.
    pub fn request_without_params(&mut self, method: &str) -> io::Result<Value> {
        let id = self.client.request_without_params(method)?;
        self.response(method, id)
    }

    /// Send a request without params and return its id without waiting,
    /// so the caller can act before awaiting [`Self::response`].
    pub fn start_request_without_params(&mut self, method: &str) -> io::Result<u64> {
        self.client.request_without_params(method)
    }

    /// Await the response to request `id`, keeping other messages routed.
    pub fn response(&mut self, method: &str, id: u64) -> io::Result<Value> {
        let response = self.receive_matching(0, |message| {
            message.get("id") == Some(&json!(id)) && message.get("method").is_none()
        })?;
        if let Some(error) = response.get("error") {
            return Err(io::Error::other(format!("{method} failed: {error}")));
        }
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    pub fn notify(&mut self, method: &str, params: Value) -> io::Result<()> {
        self.client.notify(method, params)
    }

    pub fn open(&mut self, uri: &str, version: i32, text: &str) -> io::Result<()> {
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument": {
                "uri": uri, "languageId": "r", "version": version, "text": text
            }}),
        )
    }

    pub fn change(&mut self, uri: &str, version: i32, changes: Value) -> io::Result<()> {
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": uri, "version": version},
                "contentChanges": changes
            }),
        )
    }

    pub fn close(&mut self, uri: &str) -> io::Result<()> {
        self.notify(
            "textDocument/didClose",
            json!({"textDocument": {"uri": uri}}),
        )
    }

    /// Mark the currently routed transcript. Pair with
    /// `published_diagnostics_after` to require a publication caused by a
    /// later action rather than reusing an already-routed one.
    ///
    /// This counts read order, not server-side arrival order. A message
    /// already written by the server but not yet read receives a sequence
    /// after this mark. Callers that need a hard barrier should issue a
    /// request/response round-trip between the mark and the action, or
    /// ensure prior publications have already been consumed.
    pub fn publication_mark(&self) -> u64 {
        self.sequence
    }

    pub fn published_diagnostics_after(&mut self, uri: &str, mark: u64) -> io::Result<Value> {
        self.receive_matching(mark.saturating_add(1), |message| {
            message.get("method") == Some(&json!("textDocument/publishDiagnostics"))
                && message.pointer("/params/uri") == Some(&json!(uri))
        })
    }

    /// [`Self::published_diagnostics_after`] bounded by `timeout`; a miss
    /// is a `TimedOut` error. Tests use it to require that no publication
    /// follows an action.
    pub fn published_diagnostics_within(
        &mut self,
        uri: &str,
        mark: u64,
        timeout: std::time::Duration,
    ) -> io::Result<Value> {
        self.receive_matching_until(
            mark.saturating_add(1),
            Instant::now() + timeout,
            |message| {
                message.get("method") == Some(&json!("textDocument/publishDiagnostics"))
                    && message.pointer("/params/uri") == Some(&json!(uri))
            },
        )
    }

    /// Wait for the first `method` notification after `mark` that satisfies
    /// `predicate`.
    pub fn notification_after(
        &mut self,
        mark: u64,
        method: &str,
        predicate: impl Fn(&Value) -> bool,
    ) -> io::Result<Value> {
        self.receive_matching(mark.saturating_add(1), |message| {
            message.get("method").and_then(Value::as_str) == Some(method)
                && message.get("id").is_none()
                && predicate(message)
        })
    }

    /// Whether a message already read after `mark` satisfies `predicate`,
    /// without waiting for more.
    pub fn routed_after(&self, mark: u64, predicate: impl Fn(&Value) -> bool) -> bool {
        self.pending
            .iter()
            .any(|message| message.sequence > mark && predicate(&message.value))
    }

    /// Wait for the target URI's `publishDiagnostics` after `mark`,
    /// then drain every other `publishDiagnostics` that arrives within
    /// `idle_timeout` of the previous message. Returns a `BTreeMap` of
    /// URI → diagnostic array. The initial wait is the quiescence signal
    /// (the notification arrives after the server's debounce); the drain
    /// captures multi-URI broadcasts. No sleep: the idle timeout detects
    /// end-of-stream, it does not wait for computation.
    pub fn quiesce_diagnostics(
        &mut self,
        target_uri: &str,
        mark: u64,
        idle_timeout: std::time::Duration,
    ) -> io::Result<std::collections::BTreeMap<String, Vec<Value>>> {
        Ok(self
            .quiesce_diagnostics_timed(target_uri, mark, idle_timeout)?
            .publications)
    }

    /// Drain every `publishDiagnostics` notification with sequence > `mark`
    /// until `idle_timeout` elapses without a new message (capped at 3s).
    /// Unlike [`Self::quiesce_diagnostics`], this does not require a target
    /// URI to republish when unchanged files are deduplicated.
    pub fn drain_diagnostics_idle(
        &mut self,
        mark: u64,
        idle_timeout: std::time::Duration,
    ) -> io::Result<std::collections::BTreeMap<String, Vec<Value>>> {
        let mut result: std::collections::BTreeMap<String, Vec<Value>> =
            std::collections::BTreeMap::new();
        let collect = |msg: &Value, result: &mut std::collections::BTreeMap<String, Vec<Value>>| {
            if msg.get("method") == Some(&json!("textDocument/publishDiagnostics"))
                && let Some(uri) = msg.pointer("/params/uri").and_then(Value::as_str)
            {
                let diags = msg
                    .pointer("/params/diagnostics")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                result.insert(uri.to_string(), diags);
            }
        };
        let min_seq = mark.saturating_add(1);
        let pending_diags: Vec<Value> = self
            .pending
            .iter()
            .filter(|m| {
                m.sequence >= min_seq
                    && m.value.get("method") == Some(&json!("textDocument/publishDiagnostics"))
            })
            .map(|m| m.value.clone())
            .collect();
        for msg in &pending_diags {
            collect(msg, &mut result);
        }
        self.pending.retain(|m| {
            !(m.sequence >= min_seq
                && m.value.get("method") == Some(&json!("textDocument/publishDiagnostics")))
        });
        let hard_deadline = Instant::now() + std::time::Duration::from_secs(3);
        let mut last_received = Instant::now();
        loop {
            let next_deadline = (last_received + idle_timeout).min(hard_deadline);
            match self.client.receive_deadline(next_deadline) {
                Ok(value) => {
                    self.sequence = self.sequence.wrapping_add(1);
                    last_received = Instant::now();
                    if value.get("method") == Some(&json!("textDocument/publishDiagnostics")) {
                        collect(&value, &mut result);
                    } else {
                        self.pending.push_back(RoutedMessage {
                            sequence: self.sequence,
                            value,
                        });
                    }
                    if last_received >= hard_deadline {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::TimedOut => break,
                Err(e) => {
                    return Err(io::Error::other(format!(
                        "receive error during diagnostics idle drain: {e}"
                    )));
                }
            }
        }
        Ok(result)
    }

    /// Like [`Self::quiesce_diagnostics`], but retain the first target
    /// publication and its receipt time. A benchmark can stop its timer at
    /// that notification while still validating the settled multi-URI state.
    pub fn quiesce_diagnostics_timed(
        &mut self,
        target_uri: &str,
        mark: u64,
        idle_timeout: std::time::Duration,
    ) -> io::Result<QuiescedDiagnostics> {
        let target = self.published_diagnostics_after(target_uri, mark)?;
        let first_received_at = Instant::now();
        let mut result: std::collections::BTreeMap<String, Vec<Value>> =
            std::collections::BTreeMap::new();
        let collect = |msg: &Value, result: &mut std::collections::BTreeMap<String, Vec<Value>>| {
            if msg.get("method") == Some(&json!("textDocument/publishDiagnostics"))
                && let Some(uri) = msg.pointer("/params/uri").and_then(Value::as_str)
            {
                let diags = msg
                    .pointer("/params/diagnostics")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                result.insert(uri.to_string(), diags);
            }
        };
        collect(&target, &mut result);

        // Drain pending publications that arrived AFTER the mark (arrived
        // while waiting for the target). Older publications from prior
        // steps are left in the queue and ignored.
        let min_seq = mark.saturating_add(1);
        let pending_diags: Vec<Value> = self
            .pending
            .iter()
            .filter(|m| {
                m.sequence >= min_seq
                    && m.value.get("method") == Some(&json!("textDocument/publishDiagnostics"))
            })
            .map(|m| m.value.clone())
            .collect();
        for msg in &pending_diags {
            collect(msg, &mut result);
        }
        self.pending.retain(|m| {
            !(m.sequence >= min_seq
                && m.value.get("method") == Some(&json!("textDocument/publishDiagnostics")))
        });

        // Drain the stream with an idle timeout: keep reading while messages
        // arrive within `idle_timeout` of each other; stop on the first gap.
        let hard_deadline = Instant::now() + std::time::Duration::from_secs(3);
        let mut last_received = Instant::now();
        loop {
            let next_deadline = (last_received + idle_timeout).min(hard_deadline);
            match self.client.receive_deadline(next_deadline) {
                Ok(value) => {
                    self.sequence = self.sequence.wrapping_add(1);
                    last_received = Instant::now();
                    if value.get("method") == Some(&json!("textDocument/publishDiagnostics")) {
                        collect(&value, &mut result);
                    } else {
                        self.pending.push_back(RoutedMessage {
                            sequence: self.sequence,
                            value,
                        });
                    }
                    if last_received >= hard_deadline {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::TimedOut => break,
                Err(e) => {
                    return Err(io::Error::other(format!(
                        "receive error during quiesce drain: {e}"
                    )));
                }
            }
        }
        Ok(QuiescedDiagnostics {
            first: target,
            first_received_at,
            publications: result,
        })
    }

    /// Complete the protocol shutdown. The owning adapter remains
    /// responsible for dropping this session and bounded-joining its server.
    pub fn shutdown(&mut self) -> io::Result<()> {
        let id = self.client.request_without_params("shutdown")?;
        let _ = self.response("shutdown", id)?;
        self.notify("exit", Value::Null)
    }

    fn receive_matching(
        &mut self,
        minimum_sequence: u64,
        predicate: impl Fn(&Value) -> bool,
    ) -> io::Result<Value> {
        self.receive_matching_until(
            minimum_sequence,
            Instant::now() + rpc_receive_timeout(),
            predicate,
        )
    }

    /// [`Self::receive_matching`] with an explicit deadline; a miss is a
    /// `TimedOut` error.
    fn receive_matching_until(
        &mut self,
        minimum_sequence: u64,
        deadline: Instant,
        predicate: impl Fn(&Value) -> bool,
    ) -> io::Result<Value> {
        if let Some(index) = self
            .pending
            .iter()
            .position(|message| message.sequence >= minimum_sequence && predicate(&message.value))
        {
            return Ok(self.pending.remove(index).unwrap().value);
        }
        loop {
            let value = self.client.receive_deadline(deadline)?;
            self.sequence = self.sequence.wrapping_add(1);
            let sequence = self.sequence;
            if sequence >= minimum_sequence && predicate(&value) {
                return Ok(value);
            }
            self.pending.push_back(RoutedMessage { sequence, value });
            // A steady stream of other messages must not outlast the wait.
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "no matching message before the deadline",
                ));
            }
        }
    }
}

pub fn file_uri(path: &Path) -> io::Result<String> {
    let path = path.canonicalize()?;
    let url = url::Url::from_file_path(&path)
        .map_err(|()| io::Error::new(io::ErrorKind::InvalidInput, "path cannot form a file URI"))?;
    // WHATWG `url` leaves `[` and `]` unencoded in paths, which RFC 3986
    // (`fluent_uri` in `lsp-types` 0.96+) rejects.
    let s = url.as_str();
    Ok(if s.contains(['[', ']']) {
        s.replace('[', "%5B").replace(']', "%5D")
    } else {
        s.to_string()
    })
}
