//! The server's handle on the client: notifications, responses, and
//! server-initiated requests whose replies the main loop routes back.

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};
use lsp_server::{Message, Notification, Request, RequestId, Response, ResponseError};
use lsp_types::{Diagnostic, MessageType, Url};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How long a server-initiated request waits for the client's reply.
const REPLY_LIMIT: Duration = Duration::from_secs(10);

/// What the transport's writer thread receives.
pub(super) enum Outgoing {
    Message(Message),
    /// An error reply whose id is `null`, for input that has none.
    Unidentified(serde_json::Value),
    /// Everything queued before this is written; stop writing.
    Close,
}

#[derive(Clone)]
pub(crate) struct Client {
    inner: Arc<Inner>,
}

struct Inner {
    outgoing: Sender<Outgoing>,
    /// Replies awaited by server-initiated requests. `None` once the
    /// connection closed, so later requests fail instead of waiting.
    pending: Mutex<Option<HashMap<RequestId, Sender<Response>>>>,
    next_id: AtomicI32,
}

/// Why a server-initiated request produced no result.
#[derive(Debug)]
pub(crate) enum ClientError {
    /// The connection closed before the client replied.
    Closed,
    /// The client did not reply in time.
    TimedOut,
    /// The client answered with an error.
    Response(ResponseError),
    /// The client's result does not have the expected shape.
    Decode(serde_json::Error),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Closed => f.write_str("connection closed before the client replied"),
            ClientError::TimedOut => write!(f, "no reply within {}s", REPLY_LIMIT.as_secs()),
            ClientError::Response(error) => write!(f, "{} (code {})", error.message, error.code),
            ClientError::Decode(error) => write!(f, "malformed reply: {error}"),
        }
    }
}

impl Client {
    pub(super) fn new(outgoing: Sender<Outgoing>) -> Self {
        Client {
            inner: Arc::new(Inner {
                outgoing,
                pending: Mutex::new(Some(HashMap::new())),
                next_id: AtomicI32::new(0),
            }),
        }
    }

    fn send(&self, message: impl Into<Message>) {
        // The writer stops only after `exit`, when nothing more is owed.
        let _ = self.inner.outgoing.send(Outgoing::Message(message.into()));
    }

    pub(crate) fn notify<N: lsp_types::notification::Notification>(&self, params: N::Params) {
        self.send(Notification::new(N::METHOD.to_owned(), params));
    }

    pub(super) fn respond(&self, response: Response) {
        self.send(response);
    }

    /// Send a request and block until the client replies, for at most
    /// [`REPLY_LIMIT`]. Callers fall back to what they had.
    pub(crate) fn request<R: lsp_types::request::Request>(
        &self,
        params: R::Params,
    ) -> Result<R::Result, ClientError> {
        self.request_within::<R>(params, REPLY_LIMIT)
    }

    fn request_within<R: lsp_types::request::Request>(
        &self,
        params: R::Params,
        limit: Duration,
    ) -> Result<R::Result, ClientError> {
        let (id, reply) = self
            .send_request::<R>(params, true)
            .ok_or(ClientError::Closed)?;
        let response = match reply.recv_timeout(limit) {
            Ok(response) => response,
            Err(RecvTimeoutError::Disconnected) => return Err(ClientError::Closed),
            Err(RecvTimeoutError::Timeout) => {
                // A late reply is then dropped as unknown.
                if let Some(pending) = self.pending().as_mut() {
                    pending.remove(&id);
                }
                return Err(ClientError::TimedOut);
            }
        };
        match response.response_result {
            Ok(value) => serde_json::from_value(value).map_err(ClientError::Decode),
            Err(error) => Err(ClientError::Response(error)),
        }
    }

    /// Send a request without waiting for, or keeping, its reply.
    pub(crate) fn request_detached<R: lsp_types::request::Request>(&self, params: R::Params) {
        self.send_request::<R>(params, false);
    }

    fn send_request<R: lsp_types::request::Request>(
        &self,
        params: R::Params,
        await_reply: bool,
    ) -> Option<(RequestId, Receiver<Response>)> {
        let id = RequestId::from(self.inner.next_id.fetch_add(1, Ordering::Relaxed));
        let reply = if await_reply {
            let (sender, receiver) = bounded(1);
            self.pending().as_mut()?.insert(id.clone(), sender);
            Some((id.clone(), receiver))
        } else {
            None
        };
        self.send(Request::new(id, R::METHOD.to_owned(), params));
        reply
    }

    /// Route the client's reply to the request awaiting it. Replies to
    /// detached or unknown requests are dropped.
    pub(super) fn complete(&self, response: Response) {
        let waiter = self
            .pending()
            .as_mut()
            .and_then(|pending| pending.remove(&response.id));
        if let Some(waiter) = waiter {
            let _ = waiter.send(response);
        }
    }

    /// Fail every awaited request, now and later: no reply arrives once
    /// the input stopped.
    pub(super) fn stop_replies(&self) {
        self.pending().take();
    }

    /// Stop the writer after what is queued.
    pub(super) fn close(&self) {
        let _ = self.inner.outgoing.send(Outgoing::Close);
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, Option<HashMap<RequestId, Sender<Response>>>> {
        self.inner
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn publish_diagnostics(
        &self,
        uri: Url,
        diagnostics: Vec<Diagnostic>,
        version: Option<i32>,
    ) {
        self.notify::<lsp_types::notification::PublishDiagnostics>(
            lsp_types::PublishDiagnosticsParams {
                uri,
                diagnostics,
                version,
            },
        );
    }

    pub(crate) fn log_message(&self, typ: MessageType, message: impl Into<String>) {
        self.notify::<lsp_types::notification::LogMessage>(lsp_types::LogMessageParams {
            typ,
            message: message.into(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::request::WorkspaceConfiguration;

    #[test]
    fn an_unanswered_request_times_out_and_forgets_its_reply() {
        let (outgoing, sent) = crossbeam_channel::unbounded();
        let client = Client::new(outgoing);
        let result = client.request_within::<WorkspaceConfiguration>(
            lsp_types::ConfigurationParams { items: Vec::new() },
            Duration::from_millis(10),
        );
        assert!(matches!(result, Err(ClientError::TimedOut)), "{result:?}");
        assert!(client.pending().as_ref().is_some_and(HashMap::is_empty));
        let Ok(Outgoing::Message(Message::Request(request))) = sent.try_recv() else {
            panic!("the request was not sent");
        };
        // The late reply is dropped instead of reaching a waiter.
        client.complete(Response::new_ok(
            request.id,
            Vec::<serde_json::Value>::new(),
        ));
    }
}
