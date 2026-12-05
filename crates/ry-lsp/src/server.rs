//! Transport, lifecycle, and dispatch over `lsp-server` messages.
//!
//! Three threads carry the connection: a reader that frames client input,
//! a writer that frames server output, and the main loop here. The main
//! loop applies notifications in arrival order, so a request always sees
//! every notification sent before it. Requests other than `initialize` run
//! on a small worker pool, so a slow inlay-hint computation never delays a
//! document change and a handler awaiting a client reply never blocks the
//! loop that routes it.

mod client;

pub(crate) use client::{Client, ClientError, Outgoing, REPLY_LIMIT};

use crate::backend::Backend;
use crossbeam_channel::{Receiver, Sender, unbounded};
use lsp_server::{ErrorCode, Message, Notification, Request, RequestId, Response};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::ExitCode;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long `exit` waits for in-flight handlers, then for the queued
/// output to reach a client that may have stopped reading.
const EXIT_DRAIN_LIMIT: Duration = Duration::from_secs(2);
const EXIT_FLUSH_LIMIT: Duration = Duration::from_millis(500);

/// The largest frame the server reads, far above any real message. A
/// larger `Content-Length` closes the connection.
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// How many requests run at once; tower-lsp's default concurrency level.
const REQUEST_WORKERS: usize = 4;

/// A queued request handler.
type Job = Box<dyn FnOnce() + Send>;

/// Spawn a named server thread. Under `test-util` it shares the calling
/// thread's test seams.
pub(crate) fn spawn<T: Send + 'static>(
    name: &str,
    f: impl FnOnce() -> T + Send + 'static,
) -> std::thread::JoinHandle<T> {
    try_spawn(name, f).expect("spawn a language server thread")
}

pub(crate) fn try_spawn<T: Send + 'static>(
    name: &str,
    f: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<T>> {
    #[cfg(feature = "test-util")]
    let f = {
        let gates = crate::test_seam::current();
        move || {
            crate::test_seam::adopt(gates);
            f()
        }
    };
    std::thread::Builder::new().name(name.to_owned()).spawn(f)
}

pub(crate) fn serve(
    reader: impl Read + Send + 'static,
    writer: impl Write + Send + 'static,
) -> ExitCode {
    match start(reader, writer) {
        Ok(code) => code,
        Err(error) => {
            tracing::error!(%error, "cannot start the language server threads");
            ExitCode::FAILURE
        }
    }
}

fn start(
    reader: impl Read + Send + 'static,
    writer: impl Write + Send + 'static,
) -> std::io::Result<ExitCode> {
    let (outgoing, outgoing_receiver) = unbounded();
    let (written_sender, written) = crossbeam_channel::bounded::<()>(0);
    let writer_thread = try_spawn("ry-lsp-writer", move || {
        write_messages(writer, &outgoing_receiver);
        drop(written_sender);
    })?;
    let (jobs, queued) = unbounded::<Job>();
    for _ in 0..REQUEST_WORKERS {
        let queued = queued.clone();
        try_spawn("ry-lsp-request", move || {
            for job in queued {
                job();
            }
        })?;
    }

    let client = Client::new(outgoing.clone());
    let mut server = Server {
        backend: Backend::new(client.clone())?,
        client: client.clone(),
        requests: Arc::default(),
        jobs,
        phase: Phase::Uninitialized,
    };
    // Last, so an earlier failure never leaves a reader blocked on input.
    let (incoming_sender, incoming) = unbounded();
    let reader_thread = try_spawn("ry-lsp-reader", move || {
        read_messages(BufReader::new(reader), &incoming_sender, &outgoing);
    })?;
    let mut code = server.run(&incoming);

    // No client reply can arrive now, so handlers awaiting one fail at
    // once. The rest may finish within a bound; what is still running is
    // answered as cancelled. Then the output gets its own bound to flush.
    client.stop_replies();
    server.requests.wait_idle(Instant::now() + EXIT_DRAIN_LIMIT);
    server.requests.cancel_all(&client);
    client.close();
    let writer_timed_out =
        written.recv_timeout(EXIT_FLUSH_LIMIT) == Err(crossbeam_channel::RecvTimeoutError::Timeout);
    if writer_timed_out {
        tracing::warn!("the final output did not drain in time; it may end mid-message");
    }
    // A panicked transport thread looks like end of input or a finished
    // flush; it is a failure. Once `server.run` has returned, `read_messages`
    // has already seen `exit` or EOF/panic and returned; once `written`
    // disconnects, `writer_thread` has likewise returned or unwound. Join
    // directly instead of gating on `is_finished()` so a scheduling delay
    // before thread exit cannot mask a panic.
    if reader_thread.join().is_err() {
        tracing::error!("the transport reader thread panicked");
        code = ExitCode::FAILURE;
    }
    if !writer_timed_out && writer_thread.join().is_err() {
        tracing::error!("the transport writer thread panicked");
        code = ExitCode::FAILURE;
    }
    Ok(code)
}

/// Frame client input into messages until end of input, an unreadable
/// frame, or `exit`. A frame that is not a JSON-RPC 2.0 message in UTF-8
/// is answered with an error echoing a valid request `id` when one can be
/// read (or `null` otherwise), as JSON-RPC 2.0 section 5 requires, and
/// skipped.
fn read_messages(
    mut reader: impl BufRead,
    incoming: &Sender<Message>,
    rejected: &Sender<Outgoing>,
) {
    loop {
        let frame = match read_frame(&mut reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => return,
            Err(error) => {
                tracing::error!(%error, "unreadable client input; closing the connection");
                return;
            }
        };
        let message = match decode(frame) {
            Ok(message) => message,
            Err((id, code, message, error)) => {
                tracing::error!(%error, "skipping a malformed JSON-RPC message");
                let _ = rejected.send(Outgoing::Unidentified(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": code as i32, "message": message},
                })));
                continue;
            }
        };
        let exit = matches!(&message, Message::Notification(n) if n.method == "exit");
        // After `exit` the client may keep the stream open; stop reading so
        // the server can wind down without waiting on it.
        if incoming.send(message).is_err() || exit {
            return;
        }
    }
}

/// Extract a valid JSON-RPC 2.0 request `id` (string or number) from a
/// parsed value, or `null` when absent or invalid.
fn extract_request_id(value: &serde_json::Value) -> serde_json::Value {
    match value.get("id") {
        Some(id @ (serde_json::Value::String(_) | serde_json::Value::Number(_))) => id.clone(),
        _ => serde_json::Value::Null,
    }
}

/// Decode one frame, or say why it is refused: valid JSON of the wrong
/// shape is an invalid request, anything else a parse error.
fn decode(frame: Frame) -> Result<Message, (serde_json::Value, ErrorCode, &'static str, String)> {
    let parse_error = |error: String| {
        (
            serde_json::Value::Null,
            ErrorCode::ParseError,
            "Parse error",
            error,
        )
    };
    let invalid = |id: serde_json::Value, error: String| {
        (id, ErrorCode::InvalidRequest, "Invalid request", error)
    };
    if !frame.utf8 {
        return Err(parse_error(
            "the frame declares a charset other than UTF-8".to_owned(),
        ));
    }
    let value: serde_json::Value =
        serde_json::from_slice(&frame.body).map_err(|error| parse_error(error.to_string()))?;
    let id = extract_request_id(&value);
    if value.get("jsonrpc").and_then(serde_json::Value::as_str) != Some("2.0") {
        return Err(invalid(id, "expected JSON-RPC version \"2.0\"".to_owned()));
    }
    if value.get("method").is_some() && value.get("id").is_some() {
        return serde_json::from_value::<Request>(value)
            .map(Message::Request)
            .map_err(|error| invalid(id, error.to_string()));
    }
    serde_json::from_value(value).map_err(|error| invalid(id, error.to_string()))
}

/// One framed body.
struct Frame {
    body: Vec<u8>,
    /// False when a `Content-Type` header names a charset other than
    /// UTF-8. An absent charset means UTF-8.
    utf8: bool,
}

/// One `Content-Length` framed body, or `None` at end of input.
fn read_frame(reader: &mut impl BufRead) -> std::io::Result<Option<Frame>> {
    let mut length = None;
    let mut utf8 = true;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let header = line.trim_end_matches(['\r', '\n']);
        if header.is_empty() {
            break;
        }
        let Some((name, value)) = header.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            length =
                Some(value.trim().parse::<usize>().map_err(|error| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, error)
                })?);
        } else if name.trim().eq_ignore_ascii_case("content-type") {
            utf8 = value
                .split(';')
                .skip(1)
                .filter_map(|parameter| parameter.trim().split_once('='))
                .filter(|(key, _)| key.trim().eq_ignore_ascii_case("charset"))
                .all(|(_, charset)| {
                    let charset = charset.trim().trim_matches('"');
                    charset.eq_ignore_ascii_case("utf-8") || charset.eq_ignore_ascii_case("utf8")
                });
        }
    }
    let length = length.ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "missing Content-Length")
    })?;
    if length > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("Content-Length {length} exceeds the {MAX_FRAME_BYTES}-byte limit"),
        ));
    }
    // Grow the buffer as bytes arrive rather than trusting the header.
    let mut body = Vec::new();
    reader.take(length as u64).read_to_end(&mut body)?;
    if body.len() < length {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(Frame { body, utf8 }))
}

fn write_messages(mut writer: impl Write, outgoing: &Receiver<Outgoing>) {
    for item in outgoing {
        let written = match item {
            Outgoing::Message(message) => message.write(&mut writer),
            // `lsp-server` cannot express a `null` id, so frame it here.
            Outgoing::Unidentified(body) => {
                let body = body.to_string();
                write!(writer, "Content-Length: {}\r\n\r\n{body}", body.len())
                    .and_then(|()| writer.flush())
            }
            Outgoing::Close => return,
        };
        if let Err(error) = written {
            tracing::error!(%error, "cannot write to the client; dropping further output");
            return;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Uninitialized,
    Initialized,
    ShutDown,
}

struct Server {
    backend: Backend,
    client: Client,
    requests: Arc<InFlight>,
    jobs: Sender<Job>,
    phase: Phase,
}

impl Server {
    /// Handle messages until `exit` or end of input, and return the exit
    /// code. End of input without `exit` is not a failure.
    fn run(&mut self, incoming: &Receiver<Message>) -> ExitCode {
        for message in incoming {
            match message {
                Message::Request(request) => self.request(request),
                Message::Response(response) => self.client.complete(response),
                Message::Notification(notification) if notification.method == "exit" => {
                    return if self.phase == Phase::ShutDown {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::FAILURE
                    };
                }
                Message::Notification(notification) => self.notification(notification),
            }
        }
        ExitCode::SUCCESS
    }

    fn request(&mut self, request: Request) {
        let id = request.id.clone();
        let refuse = |code: ErrorCode, message: &str| {
            self.client.respond(Response::new_err(
                id.clone(),
                code as i32,
                message.to_owned(),
            ));
        };
        match (self.phase, request.method.as_str()) {
            (Phase::Uninitialized, "initialize") => match serde_json::from_value(request.params) {
                Ok(params) => {
                    let initialize = |backend: &Backend| backend.initialize(params);
                    if answer_initialize(&self.backend, &self.client, id, initialize) {
                        self.phase = Phase::Initialized;
                    }
                }
                Err(error) => refuse(ErrorCode::InvalidParams, &error.to_string()),
            },
            (Phase::Uninitialized, _) => {
                refuse(ErrorCode::ServerNotInitialized, "Server not initialized");
            }
            (Phase::ShutDown, _) | (Phase::Initialized, "initialize") => {
                refuse(ErrorCode::InvalidRequest, "Invalid request");
            }
            (Phase::Initialized, _) if self.requests.running(&id) => {
                refuse(
                    ErrorCode::InvalidRequest,
                    "a request with this id is still running",
                );
            }
            // `shutdown` accepts omitted params or `"params": null` (for
            // non-VS Code clients such as eglot, Sublime, Neovim, and Helix)
            // while rejecting non-null params without shutting down.
            (Phase::Initialized, "shutdown") if !request.params.is_null() => {
                refuse(ErrorCode::InvalidParams, "Unexpected params");
            }
            (Phase::Initialized, method) => {
                if method == "shutdown" {
                    self.phase = Phase::ShutDown;
                }
                crate::backend::handle_request(RequestDispatcher {
                    request: Some(request),
                    backend: &self.backend,
                    client: &self.client,
                    requests: &self.requests,
                    jobs: &self.jobs,
                });
            }
        }
    }

    fn notification(&mut self, notification: Notification) {
        if notification.method == "$/cancelRequest" {
            self.cancel(notification);
            return;
        }
        // Before `initialize` and after `shutdown`, only `exit` counts.
        if self.phase != Phase::Initialized {
            return;
        }
        crate::backend::handle_notification(NotificationDispatcher {
            notification: Some(notification),
            backend: &self.backend,
        });
    }

    /// Answer a cancelled request that is still running; its handler's
    /// eventual result is dropped.
    fn cancel(&self, notification: Notification) {
        let Ok(params) = serde_json::from_value::<lsp_types::CancelParams>(notification.params)
        else {
            return;
        };
        let id = match params.id {
            lsp_types::NumberOrString::Number(id) => RequestId::from(id),
            lsp_types::NumberOrString::String(id) => RequestId::from(id),
        };
        self.requests.cancel(&self.client, id);
    }
}

/// Answer `initialize` with `handler`'s result, and say whether it
/// succeeded. A failed `initialize` leaves the server uninitialized.
fn answer_initialize<T: serde::Serialize>(
    backend: &Backend,
    client: &Client,
    id: RequestId,
    handler: impl FnOnce(&Backend) -> T,
) -> bool {
    let response = respond_with("initialize", id, || handler(backend));
    let succeeded = response.response_result.is_ok();
    client.respond(response);
    succeeded
}

fn cancelled(id: RequestId) -> Response {
    Response::new_err(
        id,
        ErrorCode::RequestCanceled as i32,
        "Request cancelled".to_owned(),
    )
}

/// Requests started but not answered yet. Each start gets a fresh ticket,
/// so a cancelled handler that finishes after the client reused its id
/// cannot answer the new request.
#[derive(Default)]
struct InFlight {
    tickets: Mutex<Tickets>,
    idle: Condvar,
}

#[derive(Default)]
struct Tickets {
    running: HashMap<RequestId, u64>,
    next: u64,
}

impl InFlight {
    /// A ticket for request `id`, or `None` while a request with the same
    /// id is still running.
    fn start(&self, id: RequestId) -> Option<u64> {
        let mut tickets = self.tickets();
        if tickets.running.contains_key(&id) {
            return None;
        }
        tickets.next += 1;
        let ticket = tickets.next;
        tickets.running.insert(id, ticket);
        Some(ticket)
    }

    /// Whether a request with `id` is still running.
    fn running(&self, id: &RequestId) -> bool {
        self.tickets().running.contains_key(id)
    }

    /// Whether `ticket` still holds its request.
    fn holds(&self, id: &RequestId, ticket: u64) -> bool {
        self.tickets().running.get(id) == Some(&ticket)
    }

    /// Send the response of the request started with `ticket`, unless that
    /// request was already answered. Sending under the lock orders it
    /// before the `exit` drain's writer stop.
    fn answer(&self, client: &Client, ticket: u64, response: Response) {
        let mut tickets = self.tickets();
        if tickets.running.get(&response.id) == Some(&ticket) {
            tickets.running.remove(&response.id);
            client.respond(response);
        }
        if tickets.running.is_empty() {
            self.idle.notify_all();
        }
    }

    /// Answer request `id` as cancelled if it is still running; its
    /// handler's eventual result is dropped.
    fn cancel(&self, client: &Client, id: RequestId) {
        let mut tickets = self.tickets();
        if tickets.running.remove(&id).is_some() {
            client.respond(cancelled(id));
        }
        if tickets.running.is_empty() {
            self.idle.notify_all();
        }
    }

    /// Answer every request still running as cancelled.
    fn cancel_all(&self, client: &Client) {
        for (id, _) in self.tickets().running.drain() {
            client.respond(cancelled(id));
        }
    }

    fn wait_idle(&self, deadline: Instant) {
        let timeout = deadline.saturating_duration_since(Instant::now());
        let _ = self
            .idle
            .wait_timeout_while(self.tickets(), timeout, |tickets| {
                !tickets.running.is_empty()
            });
    }

    fn tickets(&self) -> std::sync::MutexGuard<'_, Tickets> {
        self.tickets.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Run a handler for `method`, logging a panic instead of unwinding.
pub(crate) fn contain<T>(method: &str, handler: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(handler))
        .map_err(|payload| {
            let detail = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("a non-string panic payload");
            tracing::error!(method, detail, "the handler panicked");
        })
        .ok()
}

/// Run the handler of request `id` and turn its result, or its panic, into
/// the response.
fn respond_with<T: serde::Serialize>(
    method: &str,
    id: RequestId,
    handler: impl FnOnce() -> T,
) -> Response {
    let internal_error = |id, message: &str| {
        Response::new_err(id, ErrorCode::InternalError as i32, message.to_owned())
    };
    let Some(result) = contain(method, handler) else {
        return internal_error(id, "the request handler panicked");
    };
    match serde_json::to_value(result) {
        Ok(result) => Response {
            id,
            response_result: Ok(result),
        },
        Err(error) => {
            tracing::error!(method, %error, "cannot serialize a request result");
            internal_error(id, "the request result could not be serialized")
        }
    }
}

/// Routes one request to the first matching handler. Handlers run on the
/// worker pool with a clone of the backend.
pub(crate) struct RequestDispatcher<'a> {
    request: Option<Request>,
    backend: &'a Backend,
    client: &'a Client,
    requests: &'a Arc<InFlight>,
    jobs: &'a Sender<Job>,
}

impl RequestDispatcher<'_> {
    pub(crate) fn on<R>(mut self, handler: fn(&Backend, R::Params) -> R::Result) -> Self
    where
        R: lsp_types::request::Request,
        R::Params: Send + 'static,
        R::Result: 'static,
    {
        let Some(request) = self.request.take_if(|request| request.method == R::METHOD) else {
            return self;
        };
        let id = request.id;
        let params = match serde_json::from_value::<R::Params>(request.params) {
            Ok(params) => params,
            Err(error) => {
                self.client.respond(Response::new_err(
                    id,
                    ErrorCode::InvalidParams as i32,
                    error.to_string(),
                ));
                return self;
            }
        };
        let Some(ticket) = self.requests.start(id.clone()) else {
            self.client.respond(Response::new_err(
                id,
                ErrorCode::InvalidRequest as i32,
                "a request with this id is still running".to_owned(),
            ));
            return self;
        };
        let backend = self.backend.clone();
        let client = self.client.clone();
        let requests = Arc::clone(self.requests);
        let job: Job = Box::new({
            let id = id.clone();
            move || {
                // A request cancelled while queued never runs.
                if requests.holds(&id, ticket) {
                    let response = respond_with(R::METHOD, id, || handler(&backend, params));
                    requests.answer(&client, ticket, response);
                }
            }
        });
        if self.jobs.send(job).is_err() {
            tracing::error!(method = R::METHOD, "the request workers stopped");
            self.requests.cancel(self.client, id);
        }
        self
    }

    /// Answer a request no handler matched.
    pub(crate) fn finish(self) {
        if let Some(request) = self.request {
            self.client.respond(Response::new_err(
                request.id,
                ErrorCode::MethodNotFound as i32,
                "Method not found".to_owned(),
            ));
        }
    }
}

/// Routes one notification to the first matching handler, which runs on
/// the main loop before the next message is read.
pub(crate) struct NotificationDispatcher<'a> {
    notification: Option<Notification>,
    backend: &'a Backend,
}

impl NotificationDispatcher<'_> {
    pub(crate) fn on<N>(mut self, handler: fn(&Backend, N::Params)) -> Self
    where
        N: lsp_types::notification::Notification,
    {
        let Some(notification) = self
            .notification
            .take_if(|notification| notification.method == N::METHOD)
        else {
            return self;
        };
        match serde_json::from_value(notification.params) {
            // One bad notification must not end the main loop.
            Ok(params) => {
                contain(N::METHOD, || handler(self.backend, params));
            }
            Err(error) => {
                tracing::warn!(method = N::METHOD, %error, "ignoring malformed notification")
            }
        }
        self
    }

    /// Log a notification no handler matched. `$/` notifications are
    /// optional by protocol and ignored silently.
    pub(crate) fn finish(self) {
        if let Some(notification) = self.notification
            && !notification.method.starts_with("$/")
        {
            tracing::warn!(method = %notification.method, "ignoring unknown notification");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// A server over channels instead of streams, with its worker queue.
    fn test_server() -> (Server, Receiver<Outgoing>, Receiver<Job>) {
        let (outgoing, sent) = unbounded();
        let (jobs, queued) = unbounded();
        let client = Client::new(outgoing);
        let server = Server {
            backend: Backend::new(client.clone()).unwrap(),
            client,
            requests: Arc::default(),
            jobs,
            phase: Phase::Uninitialized,
        };
        (server, sent, queued)
    }

    #[test]
    fn a_request_reusing_a_running_id_is_refused_and_leaves_the_first_alone() {
        let (server, sent_messages, queued) = test_server();
        let id = RequestId::from(3);
        let dispatch = |server: &Server| {
            RequestDispatcher {
                request: Some(Request::new(id.clone(), "shutdown".to_owned(), Value::Null)),
                backend: &server.backend,
                client: &server.client,
                requests: &server.requests,
                jobs: &server.jobs,
            }
            .on::<lsp_types::request::Shutdown>(|_, ()| ())
            .finish();
        };
        dispatch(&server);
        let first = server.requests.tickets().running[&id];
        dispatch(&server);

        let replies = sent(&sent_messages);
        assert_eq!(replies.len(), 1, "{replies:?}");
        assert_eq!(replies[0]["id"], json!(3));
        assert_eq!(
            replies[0]["error"]["code"],
            json!(ErrorCode::InvalidRequest as i32)
        );
        assert!(server.requests.holds(&id, first));
        assert_eq!(queued.len(), 1, "only the first request was queued");
        // The first request still answers once it runs.
        queued.try_recv().unwrap()();
        let replies = sent(&sent_messages);
        assert_eq!(replies.len(), 1, "{replies:?}");
        assert_eq!(replies[0]["id"], json!(3));
        assert!(replies[0].get("error").is_none(), "{replies:?}");
    }

    #[test]
    fn a_panicking_notification_handler_is_contained() {
        let (server, _sent, _queued) = test_server();
        let notification = |method: &str| {
            Some(Notification::new(
                method.to_owned(),
                json!({"textDocument": {"uri": "file:///a.R"}}),
            ))
        };
        NotificationDispatcher {
            notification: notification("textDocument/didClose"),
            backend: &server.backend,
        }
        .on::<lsp_types::notification::DidCloseTextDocument>(|_, _| panic!("boom"))
        .finish();
        // The loop goes on to the next notification.
        static RAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        NotificationDispatcher {
            notification: notification("textDocument/didClose"),
            backend: &server.backend,
        }
        .on::<lsp_types::notification::DidCloseTextDocument>(|_, _| {
            RAN.store(true, std::sync::atomic::Ordering::Relaxed);
        })
        .finish();
        assert!(RAN.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn a_panicking_initialize_answers_internal_error_and_stays_uninitialized() {
        let (mut server, sent_messages, _queued) = test_server();
        let succeeded = answer_initialize(
            &server.backend,
            &server.client,
            RequestId::from(1),
            |_| -> () { panic!("boom") },
        );
        assert!(!succeeded);
        let replies = sent(&sent_messages);
        assert_eq!(
            replies[0]["error"]["code"],
            json!(ErrorCode::InternalError as i32)
        );
        // Still uninitialized: a later request is refused as such.
        server.request(Request::new(
            RequestId::from(2),
            "shutdown".to_owned(),
            Value::Null,
        ));
        assert!(server.phase == Phase::Uninitialized);
        let replies = sent(&sent_messages);
        assert_eq!(
            replies[0]["error"]["code"],
            json!(ErrorCode::ServerNotInitialized as i32)
        );
    }

    fn sent(outgoing: &Receiver<Outgoing>) -> Vec<Value> {
        outgoing
            .try_iter()
            .map(|item| match item {
                Outgoing::Message(message) => serde_json::to_value(message).unwrap(),
                Outgoing::Unidentified(body) => body,
                Outgoing::Close => json!("close"),
            })
            .collect()
    }

    #[test]
    fn a_cancelled_handler_cannot_answer_a_reused_id() {
        let (outgoing, receiver) = unbounded();
        let client = Client::new(outgoing);
        let requests = InFlight::default();
        let id = RequestId::from(7);
        let stale = requests.start(id.clone()).unwrap();
        requests.cancel(&client, id.clone());
        let fresh = requests.start(id.clone()).unwrap();
        assert!(!requests.holds(&id, stale));
        assert_eq!(requests.start(id.clone()), None, "the id is in flight");
        requests.answer(&client, stale, Response::new_ok(id.clone(), "stale"));
        requests.answer(&client, fresh, Response::new_ok(id.clone(), "fresh"));
        let ids_and_results: Vec<_> = sent(&receiver)
            .into_iter()
            .map(|message| (message["id"].clone(), message.get("result").cloned()))
            .collect();
        assert_eq!(
            ids_and_results,
            [(json!(7), None), (json!(7), Some(json!("fresh")))]
        );
    }

    #[test]
    fn a_panicking_handler_answers_with_an_internal_error() {
        let response = respond_with("test", RequestId::from(1), || -> () { panic!("boom") });
        let error = response.response_result.expect_err("an error response");
        assert_eq!(error.code, ErrorCode::InternalError as i32);
    }

    #[test]
    fn an_oversized_content_length_is_invalid_data() {
        let header = format!("Content-Length: {}\r\n\r\n", MAX_FRAME_BYTES + 1);
        let error = read_frame(&mut header.as_bytes()).err().expect("an error");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        let at_limit = format!("Content-Length: {MAX_FRAME_BYTES}\r\n\r\n");
        let error = read_frame(&mut at_limit.as_bytes())
            .err()
            .expect("an error");
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof, "{error}");
    }

    #[test]
    fn malformed_frames_echo_valid_request_ids_and_reading_continues() {
        let frame = |body: &str| format!("Content-Length: {}\r\n\r\n{body}", body.len());
        let input = [
            frame("{oops"),
            frame("[1]"),
            frame(r#"{"jsonrpc":"1.0","method":"initialized"}"#),
            frame(r#"{"jsonrpc":"1.0","id":42,"method":"initialize"}"#),
            frame(r#"{"jsonrpc":"2.0","id":"req-1"}"#),
            frame(r#"{"jsonrpc":"2.0","id":{"bad":true},"method":123}"#),
            frame(r#"{"jsonrpc":"2.0","id":1.5,"method":123}"#),
            frame(r#"{"jsonrpc":"2.0","id":"r","method":123,"result":null}"#),
            format!(
                "Content-Type: application/vscode-jsonrpc; charset=latin1\r\n{}",
                frame(r#"{"jsonrpc":"2.0","id":7,"method":"initialized"}"#)
            ),
            frame(r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#),
        ]
        .concat();
        let (incoming, received) = unbounded();
        let (rejected, replies) = unbounded();
        read_messages(input.as_bytes(), &incoming, &rejected);
        let codes: Vec<_> = sent(&replies)
            .into_iter()
            .map(|reply| (reply["id"].clone(), reply["error"]["code"].clone()))
            .collect();
        assert_eq!(
            codes,
            [
                (Value::Null, json!(ErrorCode::ParseError as i32)),
                (Value::Null, json!(ErrorCode::InvalidRequest as i32)),
                (Value::Null, json!(ErrorCode::InvalidRequest as i32)),
                (json!(42), json!(ErrorCode::InvalidRequest as i32)),
                (json!("req-1"), json!(ErrorCode::InvalidRequest as i32)),
                (Value::Null, json!(ErrorCode::InvalidRequest as i32)),
                (json!(1.5), json!(ErrorCode::InvalidRequest as i32)),
                (json!("r"), json!(ErrorCode::InvalidRequest as i32)),
                (Value::Null, json!(ErrorCode::ParseError as i32)),
            ]
        );
        assert!(matches!(
            received.try_recv(),
            Ok(Message::Notification(notification))
                if notification.method == "initialized"
        ));
    }
}
