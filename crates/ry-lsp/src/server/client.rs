//! The server's handle on the client: notifications, responses, and
//! server-initiated requests whose replies the main loop routes back.

use crossbeam_channel::Sender;
use lsp_server::{Message, Notification, Request, RequestId, Response, ResponseError};
use lsp_types::{Diagnostic, MessageType, Url};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How long a server-initiated request waits for the client's reply.
pub(crate) const REPLY_LIMIT: Duration = Duration::from_secs(10);

/// What the transport's writer thread receives.
pub(crate) enum Outgoing {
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

type ReplyCallback = Box<dyn FnOnce(Result<Response, ClientError>) + Send>;

struct Inner {
    outgoing: Sender<Outgoing>,
    /// Replies awaited by server-initiated requests. `None` once the
    /// connection closed, so later requests fail instead of waiting.
    pending: Mutex<Option<HashMap<RequestId, ReplyCallback>>>,
    next_id: AtomicI32,
}

/// Why a server-initiated request produced no result.
#[derive(Debug)]
pub(crate) enum ClientError {
    /// The connection closed before the client replied.
    Closed,
    /// The client answered with an error.
    Response(ResponseError),
    /// The client's result does not have the expected shape.
    Decode(serde_json::Error),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Closed => f.write_str("connection closed before the client replied"),
            ClientError::Response(error) => write!(f, "{} (code {})", error.message, error.code),
            ClientError::Decode(error) => write!(f, "malformed reply: {error}"),
        }
    }
}

impl Client {
    pub(crate) fn new(outgoing: Sender<Outgoing>) -> Self {
        Client {
            inner: Arc::new(Inner {
                outgoing,
                pending: Mutex::new(Some(HashMap::new())),
                next_id: AtomicI32::new(0),
            }),
        }
    }

    /// Queue `message`; false once the writer stopped, after `exit` or a
    /// write error.
    fn send(&self, message: impl Into<Message>) -> bool {
        self.inner
            .outgoing
            .send(Outgoing::Message(message.into()))
            .is_ok()
    }

    pub(crate) fn notify<N: lsp_types::notification::Notification>(&self, params: N::Params) {
        self.send(Notification::new(N::METHOD.to_owned(), params));
    }

    pub(super) fn respond(&self, response: Response) {
        self.send(response);
    }

    /// Send a request and invoke `on_reply` on the main loop once the client
    /// answers (or when the connection closes), without blocking the caller.
    /// Returns the `RequestId` so the caller can drop a superseded or
    /// timed-out waiter via [`Self::cancel_pending`]. When `None` is returned
    /// the request was never sent and `on_reply` will not run; callers must
    /// fall back on their own.
    pub(crate) fn request_callback<R: lsp_types::request::Request>(
        &self,
        params: R::Params,
        on_reply: impl FnOnce(Result<R::Result, ClientError>) + Send + 'static,
    ) -> Option<RequestId> {
        let id = RequestId::from(self.inner.next_id.fetch_add(1, Ordering::Relaxed));
        let callback: ReplyCallback = Box::new(move |outcome: Result<Response, ClientError>| {
            let parsed = outcome.and_then(|response| match response.response_result {
                Ok(value) => serde_json::from_value(value).map_err(ClientError::Decode),
                Err(error) => Err(ClientError::Response(error)),
            });
            on_reply(parsed);
        });
        let inserted = {
            let mut pending = self.pending();
            match pending.as_mut() {
                Some(map) => {
                    map.insert(id.clone(), callback);
                    true
                }
                None => false,
            }
        };
        if !inserted {
            return None;
        }
        if !self.send(Request::new(id.clone(), R::METHOD.to_owned(), params)) {
            if let Some(pending) = self.pending().as_mut() {
                pending.remove(&id);
            }
            return None;
        }
        Some(id)
    }

    /// Drop an unanswered request waiter (on timeout, superseding, or shutdown).
    /// Any late reply from the client is then ignored cleanly.
    pub(crate) fn cancel_pending(&self, id: &RequestId) {
        if let Some(pending) = self.pending().as_mut() {
            pending.remove(id);
        }
    }

    /// Send a request without waiting for, or keeping, its reply.
    pub(crate) fn request_detached<R: lsp_types::request::Request>(&self, params: R::Params) {
        let id = RequestId::from(self.inner.next_id.fetch_add(1, Ordering::Relaxed));
        self.send(Request::new(id, R::METHOD.to_owned(), params));
    }

    /// Route the client's reply to the request awaiting it. Replies to
    /// detached or unknown requests are dropped.
    pub(super) fn complete(&self, response: Response) {
        let callback = self
            .pending()
            .as_mut()
            .and_then(|pending| pending.remove(&response.id));
        if let Some(callback) = callback {
            callback(Ok(response));
        }
    }

    /// Fail every awaited request, now and later: no reply arrives once
    /// the input stopped.
    pub(super) fn stop_replies(&self) {
        let pending = self.pending().take();
        if let Some(pending) = pending {
            for (_, callback) in pending {
                callback(Err(ClientError::Closed));
            }
        }
    }

    /// Stop the writer after what is queued.
    pub(super) fn close(&self) {
        let _ = self.inner.outgoing.send(Outgoing::Close);
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, Option<HashMap<RequestId, ReplyCallback>>> {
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
    use std::sync::atomic::AtomicBool;

    #[test]
    fn cancelling_a_pending_request_forgets_its_late_reply() {
        let (outgoing, sent) = crossbeam_channel::unbounded();
        let client = Client::new(outgoing);
        let called = Arc::new(AtomicBool::new(false));
        let called_clone = Arc::clone(&called);
        let id = client
            .request_callback::<WorkspaceConfiguration>(
                lsp_types::ConfigurationParams { items: Vec::new() },
                move |_| {
                    called_clone.store(true, Ordering::SeqCst);
                },
            )
            .expect("request queued");
        client.cancel_pending(&id);
        assert!(client.pending().as_ref().is_some_and(HashMap::is_empty));
        let Ok(Outgoing::Message(Message::Request(request))) = sent.try_recv() else {
            panic!("the request was not sent");
        };
        assert_eq!(request.id, id);
        // The late reply is dropped instead of reaching the cancelled waiter.
        client.complete(Response::new_ok(
            request.id,
            Vec::<serde_json::Value>::new(),
        ));
        assert!(!called.load(Ordering::SeqCst));
    }

    #[test]
    fn stop_replies_notifies_pending_callbacks_with_closed() {
        let (outgoing, _sent) = crossbeam_channel::unbounded();
        let client = Client::new(outgoing);
        let (tx, rx) = crossbeam_channel::bounded(1);
        client
            .request_callback::<WorkspaceConfiguration>(
                lsp_types::ConfigurationParams { items: Vec::new() },
                move |result| {
                    let _ = tx.send(matches!(result, Err(ClientError::Closed)));
                },
            )
            .expect("request queued");
        client.stop_replies();
        assert_eq!(rx.try_recv().ok(), Some(true));
        // Requests started after stop_replies fail immediately.
        assert!(
            client
                .request_callback::<WorkspaceConfiguration>(
                    lsp_types::ConfigurationParams { items: Vec::new() },
                    |_| {},
                )
                .is_none()
        );
    }
}
