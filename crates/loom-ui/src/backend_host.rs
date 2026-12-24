//! The backend host service that owns the protocol connection worker.

#[cfg(all(not(target_family = "wasm"), test))]
use std::sync::mpsc;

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
    /// Natively this awaits a oneshot channel fed by the multiplexed native
    /// WebSocket runtime; in the browser it awaits a channel fed by the
    /// WebSocket's `onmessage` callback. Either way, callers just do
    /// `pending.wait().await`.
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
    #[cfg(not(target_family = "wasm"))]
    pub(crate) _subscription: Option<loom_local::RemoteSubscription>,
}

/// A subscription a test answers itself.
#[cfg(all(not(target_family = "wasm"), test))]
pub(crate) struct TestSubscription {
    pub(crate) request: RequestEnvelope,
    pub(crate) answers: futures_channel::mpsc::UnboundedSender<ResponseEnvelope>,
}

/// Owns the protocol connection.
///
/// Both native and browser builds multiplex overlapping in-flight requests and
/// server-push subscriptions over one WebSocket connection, correlating answers
/// by request id so UI handlers never block the GPUI thread or wait behind
/// unrelated slow requests.
#[derive(Clone)]
pub(crate) struct BackendWorker {
    #[cfg(not(target_family = "wasm"))]
    connection: Option<ClientConnection>,
    #[cfg(all(not(target_family = "wasm"), test))]
    jobs: Option<mpsc::Sender<Job>>,
    #[cfg(all(not(target_family = "wasm"), test))]
    test_subscriptions: Option<mpsc::Sender<TestSubscription>>,
    #[cfg(target_family = "wasm")]
    connection: ClientConnection,
    secure_for_secrets: bool,
}

#[cfg(all(not(target_family = "wasm"), test))]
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
                connection: None,
                jobs: Some(jobs),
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

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn spawn(connection: ClientConnection) -> Self {
        let secure_for_secrets = connection.secure_for_secrets();
        Self {
            connection: Some(connection),
            #[cfg(test)]
            jobs: None,
            #[cfg(test)]
            test_subscriptions: None,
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
    /// transport and that worker can.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn subscribe(&self, request: RequestEnvelope) -> Option<EventStream> {
        #[cfg(test)]
        if let Some(subscriptions) = &self.test_subscriptions {
            let (answers, receiver) = futures_channel::mpsc::unbounded();
            subscriptions
                .send(TestSubscription { request, answers })
                .ok()?;
            return Some(EventStream {
                answers: receiver,
                _subscription: None,
            });
        }
        self.connection.as_ref()?.subscribe(request)
    }

    #[cfg(target_family = "wasm")]
    pub(crate) fn subscribe(&self, request: RequestEnvelope) -> Option<EventStream> {
        self.connection.subscribe(request)
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn submit(&self, request: RequestEnvelope) -> PendingResponse {
        let request_id = request.request_id;
        let (reply, receiver) = oneshot::channel();
        if let Some(connection) = &self.connection {
            connection.submit(request, reply);
            return PendingResponse {
                request_id,
                reply: receiver,
            };
        }
        #[cfg(test)]
        if let Some(jobs) = &self.jobs {
            if jobs.send(Job { request, reply }).is_err() {
                let (_, receiver) = oneshot::channel();
                return PendingResponse {
                    request_id,
                    reply: receiver,
                };
            }
            return PendingResponse {
                request_id,
                reply: receiver,
            };
        }
        let (_, receiver) = oneshot::channel();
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
