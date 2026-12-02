//! The backend host service that owns the protocol connection worker.

#[cfg(not(target_family = "wasm"))]
use std::sync::mpsc::{self, Sender};

use futures_channel::oneshot;
use loom_core::{ErrorCode, LoomError, RequestId};
use loom_protocol::{RequestEnvelope, ResponseEnvelope};

use crate::connection::ClientConnection;

/// A submitted request whose response has not arrived yet.
pub(crate) struct PendingResponse {
    request_id: RequestId,
    reply: oneshot::Receiver<ResponseEnvelope>,
}

impl PendingResponse {
    /// Awaits the worker's answer.
    ///
    /// Natively this runs on a background OS thread and the underlying
    /// worker call is a genuine blocking wait; in the browser it awaits a
    /// channel fed by the WebSocket's `onmessage` callback. Either way,
    /// callers just do `pending.wait().await`.
    pub(crate) async fn wait(self) -> ResponseEnvelope {
        self.reply.await.unwrap_or_else(|_| {
            ResponseEnvelope::failure(
                self.request_id,
                LoomError::new(
                    ErrorCode::Internal,
                    "the client connection worker stopped before answering",
                    false,
                ),
            )
        })
    }
}

/// The pushed answers to one subscribed events request. Dropping it ends the
/// subscription.
pub(crate) struct EventStream {
    pub(crate) answers: futures_channel::mpsc::UnboundedReceiver<ResponseEnvelope>,
    /// Tells the worker to stop, on a transport that subscribed with it.
    #[cfg(target_family = "wasm")]
    pub(crate) _subscription: crate::browser::Subscription,
}

/// A subscription a test answers itself.
#[cfg(all(not(target_family = "wasm"), test))]
pub(crate) struct TestSubscription {
    pub(crate) request: RequestEnvelope,
    pub(crate) answers: futures_channel::mpsc::UnboundedSender<ResponseEnvelope>,
}

/// Owns the protocol connection.
///
/// Natively, a dedicated worker thread executes requests in submission
/// order, which also keeps the remote transport's single in-flight request
/// contract; UI handlers submit a request and await a [`PendingResponse`] on
/// a background task, so a handler never blocks the GPUI thread on backend
/// latency. In the browser there is only one JS thread, so each submitted
/// request is instead driven forward as its own cooperative task on that
/// same thread; the browser transport already supports overlapping in-flight
/// requests (it correlates responses by request id), so no additional
/// serialization is needed there.
#[derive(Clone)]
pub(crate) struct BackendWorker {
    #[cfg(not(target_family = "wasm"))]
    jobs: Sender<Job>,
    #[cfg(all(not(target_family = "wasm"), test))]
    test_connection: Option<ClientConnection>,
    #[cfg(all(not(target_family = "wasm"), test))]
    test_subscriptions: Option<mpsc::Sender<TestSubscription>>,
    #[cfg(target_family = "wasm")]
    connection: ClientConnection,
    secure_for_secrets: bool,
}

#[cfg(not(target_family = "wasm"))]
// Test builds queue jobs without a worker thread, so nothing reads the fields.
#[cfg_attr(test, allow(dead_code))]
pub(crate) struct Job {
    pub(crate) request: RequestEnvelope,
    pub(crate) reply: oneshot::Sender<ResponseEnvelope>,
}

impl BackendWorker {
    /// A backend whose requests remain pending until the test replies.
    #[cfg(all(not(target_family = "wasm"), test))]
    pub(crate) fn deferred_for_test() -> (Self, mpsc::Receiver<Job>) {
        let (jobs, incoming) = mpsc::channel();
        (
            Self {
                jobs,
                test_connection: None,
                test_subscriptions: None,
                secure_for_secrets: true,
            },
            incoming,
        )
    }

    /// A deferred backend whose worker also pushes events.
    #[cfg(all(not(target_family = "wasm"), test))]
    pub(crate) fn pushing_for_test() -> (Self, mpsc::Receiver<Job>, mpsc::Receiver<TestSubscription>)
    {
        let (mut worker, jobs) = Self::deferred_for_test();
        let (subscriptions, incoming) = mpsc::channel();
        worker.test_subscriptions = Some(subscriptions);
        (worker, jobs, incoming)
    }

    #[cfg(all(not(target_family = "wasm"), test))]
    pub(crate) fn spawn(connection: ClientConnection) -> Self {
        let secure_for_secrets = connection.secure_for_secrets();
        let (jobs, _incoming) = mpsc::channel::<Job>();
        Self {
            jobs,
            test_connection: Some(connection),
            test_subscriptions: None,
            secure_for_secrets,
        }
    }

    #[cfg(all(not(target_family = "wasm"), not(test)))]
    pub(crate) fn spawn(connection: ClientConnection) -> Self {
        let secure_for_secrets = connection.secure_for_secrets();
        let (jobs, incoming) = mpsc::channel::<Job>();
        std::thread::spawn(move || {
            while let Ok(job) = incoming.recv() {
                let response = connection.request(job.request);
                // A dropped receiver means the view stopped caring about this
                // request; the backend has already applied it either way.
                let _ = job.reply.send(response);
            }
        });
        Self {
            jobs,
            secure_for_secrets,
        }
    }

    #[cfg(target_family = "wasm")]
    pub(crate) fn spawn(connection: ClientConnection) -> Self {
        let secure_for_secrets = connection.secure_for_secrets();
        Self {
            connection,
            secure_for_secrets,
        }
    }

    pub(crate) fn secure_for_secrets(&self) -> bool {
        self.secure_for_secrets
    }

    /// The reason the underlying transport is closed, if known.
    ///
    /// The browser returns the socket's close reason so the view can show a
    /// reconnect screen. Native transports manage their own lifecycle and
    /// report availability through worker-node status instead.
    #[cfg(target_family = "wasm")]
    pub(crate) fn connection_closed_reason(&self) -> Option<String> {
        self.connection.closed_reason()
    }

    /// Asks the worker to push the answers to an events request, if this
    /// transport and that worker can. The native transport carries one request
    /// at a time and keeps polling.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn subscribe(&self, request: RequestEnvelope) -> Option<EventStream> {
        #[cfg(test)]
        if let Some(subscriptions) = &self.test_subscriptions {
            let (answers, receiver) = futures_channel::mpsc::unbounded();
            subscriptions
                .send(TestSubscription { request, answers })
                .ok()?;
            return Some(EventStream { answers: receiver });
        }
        let _ = request;
        None
    }

    #[cfg(target_family = "wasm")]
    pub(crate) fn subscribe(&self, request: RequestEnvelope) -> Option<EventStream> {
        self.connection.subscribe(request)
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn submit(&self, request: RequestEnvelope) -> PendingResponse {
        let request_id = request.request_id;
        let (reply, receiver) = oneshot::channel();
        #[cfg(test)]
        if let Some(connection) = &self.test_connection {
            let _ = reply.send(connection.request(request));
            return PendingResponse {
                request_id,
                reply: receiver,
            };
        }
        if self.jobs.send(Job { request, reply }).is_err() {
            // The worker thread is gone; return a receiver that will
            // immediately resolve to the "stopped before answering" error.
            let (_, receiver) = oneshot::channel();
            return PendingResponse {
                request_id,
                reply: receiver,
            };
        }
        PendingResponse {
            request_id,
            reply: receiver,
        }
    }

    #[cfg(target_family = "wasm")]
    pub(crate) fn submit(&self, request: RequestEnvelope) -> PendingResponse {
        let request_id = request.request_id;
        let (reply, receiver) = oneshot::channel();
        let connection = self.connection.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let response = connection.request(request).await;
            let _ = reply.send(response);
        });
        PendingResponse {
            request_id,
            reply: receiver,
        }
    }
}
