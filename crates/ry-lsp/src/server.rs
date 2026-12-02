//! Transport, lifecycle, and dispatch over `lsp-server` messages.
//!
//! Three threads carry the connection: a reader that frames client input,
//! a writer that frames server output, and the main loop here. The main
//! loop applies notifications in arrival order, so a request always sees
//! every notification sent before it. Requests other than `initialize` run
//! on their own threads, so a slow inlay-hint computation never delays a
//! document change and a handler awaiting a client reply never blocks the
//! loop that routes it.

mod client;

pub(crate) use client::Client;

use crate::backend::Backend;
use client::Outgoing;
use crossbeam_channel::{Receiver, Sender, unbounded};
use lsp_server::{ErrorCode, Message, Notification, Request, RequestId, Response};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::ExitCode;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long `exit` waits for in-flight handlers, then for the queued
/// output to reach a client that may have stopped reading.
const EXIT_DRAIN_LIMIT: Duration = Duration::from_secs(2);
const EXIT_FLUSH_LIMIT: Duration = Duration::from_millis(500);

/// Spawn a named server thread. Under `test-util` it shares the calling
/// thread's test seams.
pub(crate) fn spawn<T: Send + 'static>(
    name: &str,
    f: impl FnOnce() -> T + Send + 'static,
) -> std::thread::JoinHandle<T> {
    try_spawn(name, f).expect("spawn a language server thread")
}

fn try_spawn<T: Send + 'static>(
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
    let (incoming_sender, incoming) = unbounded();
    spawn("ry-lsp-reader", move || {
        read_messages(BufReader::new(reader), &incoming_sender);
    });
    let (outgoing, outgoing_receiver) = unbounded();
    let (written_sender, written) = crossbeam_channel::bounded::<()>(0);
    spawn("ry-lsp-writer", move || {
        write_messages(writer, &outgoing_receiver);
        drop(written_sender);
    });

    let client = Client::new(outgoing);
    let mut server = Server {
        backend: Backend::new(client.clone()),
        client: client.clone(),
        requests: Arc::default(),
        phase: Phase::Uninitialized,
    };
    let code = server.run(&incoming);

    // No client reply can arrive now, so handlers awaiting one fail at
    // once. The rest may finish within a bound; what is still running is
    // answered as cancelled. Then the output gets its own bound to flush.
    client.stop_replies();
    server.requests.wait_idle(Instant::now() + EXIT_DRAIN_LIMIT);
    server.requests.cancel_all(&client);
    client.close();
    let _ = written.recv_timeout(EXIT_FLUSH_LIMIT);
    code
}

/// Frame client input into messages until end of input, an unreadable
/// frame, or `exit`. A frame whose body is not a JSON-RPC message is
/// logged and skipped.
fn read_messages(mut reader: impl BufRead, incoming: &Sender<Message>) {
    loop {
        let body = match read_frame(&mut reader) {
            Ok(Some(body)) => body,
            Ok(None) => return,
            Err(error) => {
                tracing::error!(%error, "unreadable client input; closing the connection");
                return;
            }
        };
        let message: Message = match serde_json::from_slice(&body) {
            Ok(message) => message,
            Err(error) => {
                tracing::error!(%error, "skipping a malformed JSON-RPC message");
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

/// One `Content-Length` framed body, or `None` at end of input.
fn read_frame(reader: &mut impl BufRead) -> std::io::Result<Option<Vec<u8>>> {
    let mut length = None;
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
        if let Some((name, value)) = header.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            length =
                Some(value.trim().parse::<usize>().map_err(|error| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, error)
                })?);
        }
    }
    let length = length.ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "missing Content-Length")
    })?;
    // Grow the buffer as bytes arrive rather than trusting the header.
    let mut body = Vec::new();
    reader.take(length as u64).read_to_end(&mut body)?;
    if body.len() < length {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(body))
}

fn write_messages(mut writer: impl Write, outgoing: &Receiver<Outgoing>) {
    for item in outgoing {
        let Outgoing::Message(message) = item else {
            return;
        };
        if let Err(error) = message.write(&mut writer) {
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
                    let result = self.backend.initialize(params);
                    self.client.respond(Response::new_ok(id, result));
                    self.phase = Phase::Initialized;
                }
                Err(error) => refuse(ErrorCode::InvalidParams, &error.to_string()),
            },
            (Phase::Uninitialized, _) => {
                refuse(ErrorCode::ServerNotInitialized, "Server not initialized");
            }
            (Phase::ShutDown, _) | (Phase::Initialized, "initialize") => {
                refuse(ErrorCode::InvalidRequest, "Invalid request");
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
        self.requests.answer(&self.client, cancelled(id));
    }
}

fn cancelled(id: RequestId) -> Response {
    Response::new_err(
        id,
        ErrorCode::RequestCanceled as i32,
        "Request cancelled".to_owned(),
    )
}

/// Requests whose handlers are still running.
#[derive(Default)]
struct InFlight {
    ids: Mutex<HashSet<RequestId>>,
    idle: Condvar,
}

impl InFlight {
    fn start(&self, id: RequestId) {
        self.ids().insert(id);
    }

    /// Send `response` unless its request was already answered. Sending
    /// under the lock orders it before the `exit` drain's writer stop.
    fn answer(&self, client: &Client, response: Response) {
        let mut ids = self.ids();
        if ids.remove(&response.id) {
            client.respond(response);
        }
        if ids.is_empty() {
            self.idle.notify_all();
        }
    }

    /// Answer every request still running as cancelled.
    fn cancel_all(&self, client: &Client) {
        for id in self.ids().drain() {
            client.respond(cancelled(id));
        }
    }

    fn wait_idle(&self, deadline: Instant) {
        let timeout = deadline.saturating_duration_since(Instant::now());
        let _ = self
            .idle
            .wait_timeout_while(self.ids(), timeout, |ids| !ids.is_empty());
    }

    fn ids(&self) -> std::sync::MutexGuard<'_, HashSet<RequestId>> {
        self.ids.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Routes one request to the first matching handler. Each handler runs on
/// its own thread with a clone of the backend.
pub(crate) struct RequestDispatcher<'a> {
    request: Option<Request>,
    backend: &'a Backend,
    client: &'a Client,
    requests: &'a Arc<InFlight>,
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
        // `shutdown` takes no params; accept an explicit `null` too.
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
        self.requests.start(id.clone());
        let backend = self.backend.clone();
        let client = self.client.clone();
        let requests = Arc::clone(self.requests);
        let worker = {
            let (id, client, requests) = (id.clone(), client.clone(), Arc::clone(&requests));
            move || {
                let response = Response::new_ok(id, handler(&backend, params));
                requests.answer(&client, response);
            }
        };
        if let Err(error) = try_spawn(R::METHOD, worker) {
            let message = format!("cannot start a request thread: {error}");
            requests.answer(
                &client,
                Response::new_err(id, ErrorCode::InternalError as i32, message),
            );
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
            Ok(params) => handler(self.backend, params),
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
