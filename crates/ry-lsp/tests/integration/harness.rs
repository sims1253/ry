//! Session plumbing and the CLI/LSP comparison helpers the LSP integration
//! tests share.

use ry_testkit::LspSession;
pub use ry_testkit::{
    Published, published_from_cli_value, published_from_lsp, published_from_lsp_diagnostics,
    ry_binary,
};
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::Duration;

pub type ClientSession = LspSession;

pub type Server = std::thread::JoinHandle<ExitCode>;

// ──────────────────────────────────────────────────────────────────────────
// Session plumbing
// ──────────────────────────────────────────────────────────────────────────

/// Sort diagnostics for order-independent comparison.
pub fn sorted_diagnostics(diagnostics: &[Value]) -> Vec<Value> {
    let mut diags: Vec<Value> = diagnostics.to_vec();
    diags.sort_by(|a, b| {
        serde_json::to_string(a)
            .unwrap_or_default()
            .cmp(&serde_json::to_string(b).unwrap_or_default())
    });
    diags
}

/// Extract and sort the diagnostics array from a publishDiagnostics
/// notification so comparison is order-independent.
pub fn normalize_diagnostics(publish: &Value) -> Vec<Value> {
    sorted_diagnostics(
        publish
            .pointer("/params/diagnostics")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]),
    )
}

/// Number of diagnostics with `code` in a publishDiagnostics notification.
pub fn count_code(publish: &Value, code: &str) -> usize {
    publish["params"]["diagnostics"]
        .as_array()
        .expect("publishDiagnostics array")
        .iter()
        .filter(|diagnostic| diagnostic["code"] == code)
        .count()
}

pub fn has_ry040(publish: &Value) -> bool {
    count_code(publish, "RY040") > 0
}

/// Deliver a watched creation event for `uri`, the way the client reports
/// a file generated outside the editor.
pub fn notify_created(session: &mut ClientSession, uri: &str) {
    notify_watched(session, uri, 1);
}

/// Send a `workspace/didChangeWatchedFiles` change event for `uri`.
pub fn notify_changed(session: &mut ClientSession, uri: &str) {
    notify_watched(session, uri, 2);
}

/// Send a `workspace/didChangeWatchedFiles` deletion event for `uri`.
pub fn notify_deleted(session: &mut ClientSession, uri: &str) {
    notify_watched(session, uri, 3);
}

fn notify_watched(session: &mut ClientSession, uri: &str, kind: u8) {
    session
        .notify(
            "workspace/didChangeWatchedFiles",
            json!({"changes": [{"uri": uri, "type": kind}]}),
        )
        .unwrap();
}

/// Open `uri` and return its next publication.
pub fn open_published(session: &mut ClientSession, uri: &str, version: i32, text: &str) -> Value {
    let mark = session.publication_mark();
    session.open(uri, version, text).unwrap();
    session.published_diagnostics_after(uri, mark).unwrap()
}

/// Replace the text of `uri` and return its next publication.
pub fn change_published(session: &mut ClientSession, uri: &str, version: i32, text: &str) -> Value {
    let mark = session.publication_mark();
    session
        .change(uri, version, json!([{"text": text}]))
        .unwrap();
    session.published_diagnostics_after(uri, mark).unwrap()
}

/// Start an in-process server on a pair of pipes. It shares this
/// thread's test seams. The caller initializes it.
pub fn spawn_server() -> (ClientSession, Server) {
    let (server_reader, client_writer) = std::io::pipe().expect("client-to-server pipe");
    let (client_reader, server_writer) = std::io::pipe().expect("server-to-client pipe");
    let server = ry_lsp::spawn_with(server_reader, server_writer);
    (LspSession::new(client_reader, client_writer), server)
}

/// Wait up to `limit` for the server thread to return its exit code.
pub fn join_server(server: Server, limit: Duration) -> ExitCode {
    let deadline = std::time::Instant::now() + limit;
    while !server.is_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "server did not stop within {limit:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    server.join().expect("server thread completes")
}

/// Spawn a server and initialize it with `roots` as workspace folders (the
/// first is also the root URI). Tests using the pull path answer the
/// server's `workspace/configuration` request themselves.
pub fn spawn_session(
    roots: &[&Path],
    capabilities: Value,
    initialization_options: Option<Value>,
) -> (ClientSession, Server) {
    let (mut session, server) = spawn_server();
    let ws_folders: Vec<Value> = roots
        .iter()
        .map(|r| {
            json!({
                "uri": file_uri(r),
                "name": r.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "fixture".to_string())
            })
        })
        .collect();
    let mut params = json!({
        "processId": null,
        "rootUri": file_uri(roots[0]),
        "capabilities": capabilities,
        "workspaceFolders": ws_folders
    });
    if let Some(options) = initialization_options {
        params["initializationOptions"] = options;
    }
    session.request("initialize", params).unwrap();
    session.notify("initialized", json!({})).unwrap();
    (session, server)
}

/// Shut down a session and require the server to exit successfully
/// within 10s, which leaves room for a loaded CI runner.
pub fn join_session(mut session: ClientSession, server: Server) {
    session.shutdown().expect("clean shutdown");
    drop(session);
    let code = join_server(server, Duration::from_secs(10));
    assert_eq!(code, ExitCode::SUCCESS, "server exit code");
}

pub fn watching_capabilities() -> Value {
    json!({"workspace": {"didChangeWatchedFiles": {"dynamicRegistration": true}}})
}

/// Answer the `client/registerCapability` request a watching client must
/// receive, returning the registered watchers.
pub fn answer_watcher_registration(session: &mut ClientSession) -> Vec<Value> {
    let request = session
        .respond_to_request("client/registerCapability", Value::Null)
        .expect("a watching session must request watcher registration");
    request["params"]["registrations"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|registration| {
            registration["registerOptions"]["watchers"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}

/// Spawn a session advertising dynamic watched-file registration and
/// answer the registration request.
pub fn spawn_watching_session(roots: &[&Path]) -> (ClientSession, Server) {
    let (mut session, server) = spawn_session(roots, watching_capabilities(), None);
    answer_watcher_registration(&mut session);
    (session, server)
}

/// Synchronization barrier: a request/response round-trip that drains
/// leftover publications so the next `publication_mark` captures only
/// future arrivals. See `LspSession::publication_mark`.
pub fn sync_barrier(session: &mut ClientSession, uri: &str) {
    let _ = session.request(
        "textDocument/inlayHint",
        json!({
            "textDocument": {"uri": uri},
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}
        }),
    );
}

// ──────────────────────────────────────────────────────────────────────────
// CLI/LSP comparison
// ──────────────────────────────────────────────────────────────────────────

/// Percent-encoded `file://` URI for `path` (the testkit encoder, which
/// the server itself accepts).
pub fn file_uri(path: &Path) -> String {
    ry_testkit::file_uri(path).unwrap()
}

/// Run `ry check --output-format json <extra> <target>` in `root` and return
/// the sorted findings relative to `root`. This blocks the calling thread.
/// The child never talks to an in-process server, so a server sharing the
/// runtime only pauses until the child exits.
pub fn cli_diagnostics(
    root: &Path,
    target: impl AsRef<std::ffi::OsStr>,
    extra: &[&str],
) -> Vec<Published> {
    let output = Command::new(ry_binary())
        .current_dir(root)
        .args(["check", "--output-format", "json"])
        .args(extra)
        .arg(target)
        .output()
        .expect("run ry check");
    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let values: Vec<Value> = serde_json::from_slice(&output.stdout).expect("CLI JSON output");
    let mut diagnostics: Vec<_> = values
        .iter()
        .map(|value| published_from_cli_value(value, root))
        .collect();
    diagnostics.sort();
    diagnostics
}
