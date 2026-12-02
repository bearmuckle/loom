//! Server push for event reads.
//!
//! A subscription repeats one events request on the client's behalf, each time
//! the journal gains something, and sends only the answers that carry news.
//! Every read is an ordinary request, so authorization, filtering, paging and
//! resynchronization are the ones a polling client gets.

use loom_core::AgentSessionId;
use loom_protocol::{EventsRequest, EventsResponse, ServerResponse};

use super::server::{ConnectionControl, ConnectionLimits, try_send_response};
use super::*;

/// Most event subscriptions one connection may hold.
pub(super) const MAX_SUBSCRIPTIONS: usize = 8;

/// Shortest time between two reads of a session subscription, which batches the
/// appends of a streaming run.
const SESSION_INTERVAL: Duration = Duration::from_millis(250);
const WORKSPACE_INTERVAL: Duration = Duration::from_millis(1_000);
/// Longest a subscription goes without reading, should an append go unsignalled.
const FALLBACK_INTERVAL: Duration = Duration::from_secs(30);

pub(super) fn start(
    request: RequestEnvelope,
    connection: &InProcessConnection,
    outgoing: &mpsc::Sender<Message>,
    control: &mpsc::Sender<ConnectionControl>,
    pending: &mut HashMap<RequestId, JoinHandle<()>>,
    limits: &ConnectionLimits,
) {
    let request_id = request.request_id;
    let refuse = |error| {
        let response = ResponseEnvelope::failure(request_id, error);
        let _ = try_send_response(outgoing, response, control);
    };
    let session_id = match &request.request {
        ClientRequest::Events(EventsRequest::GetSessionEvents {
            session_id: Some(session_id),
            workspace_id: None,
            ..
        }) => Some(*session_id),
        ClientRequest::Events(EventsRequest::GetWorkspaceSessionEvents { .. }) => None,
        _ => {
            return refuse(LoomError::invalid_request(
                "only session events and workspace session events can be subscribed to",
            ));
        }
    };
    pending.retain(|_, task| !task.is_finished());
    // A repeated id replaces the subscription it named.
    if let Some(previous) = pending.remove(&request_id) {
        previous.abort();
    }
    let Ok(permit) = limits.subscriptions.clone().try_acquire_owned() else {
        return refuse(LoomError::new(
            ErrorCode::Backpressure,
            "the connection is at its event subscription limit",
            true,
        ));
    };
    let connection = connection.clone();
    let outgoing = outgoing.clone();
    let control = control.clone();
    let task = tokio::spawn(async move {
        let _permit = permit;
        follow(request, session_id, connection, outgoing, control).await;
    });
    pending.insert(request_id, task);
}

async fn follow(
    mut request: RequestEnvelope,
    session_id: Option<AgentSessionId>,
    connection: InProcessConnection,
    outgoing: mpsc::Sender<Message>,
    control: mpsc::Sender<ConnectionControl>,
) {
    let request_id = request.request_id;
    let interval = match session_id {
        Some(_) => SESSION_INTERVAL,
        None => WORKSPACE_INTERVAL,
    };
    let mut first = true;
    loop {
        // Watched and marked before the read, so an append that lands while the
        // read runs is not missed.
        let watched = connection.watch_journal().and_then(|changes| {
            let marker = session_id
                .map(|session_id| connection.session_marker(session_id))
                .transpose()?;
            Ok((changes, marker))
        });
        let (mut changes, marker) = match watched {
            Ok(watched) => watched,
            Err(error) => {
                let response = ResponseEnvelope::failure(request_id, error);
                let _ = try_send_response(&outgoing, response, &control);
                return;
            }
        };
        let reader = connection.clone();
        let read = request.clone();
        let Ok(response) = spawn_blocking(move || reader.request(read)).await else {
            return;
        };
        let step = advance(&mut request.request, &response);
        if (first || step.news) && try_send_response(&outgoing, response, &control).is_err() {
            return;
        }
        first = false;
        if step.ended {
            return;
        }
        if step.more {
            continue;
        }
        tokio::time::sleep(interval).await;
        let fallback = tokio::time::Instant::now() + FALLBACK_INTERVAL;
        // Appends to other sessions do not cost this subscription a read.
        while let Ok(Ok(())) = tokio::time::timeout_at(fallback, changes.changed()).await {
            let Some(session_id) = session_id else {
                break;
            };
            if connection.session_marker(session_id).ok() != marker {
                break;
            }
        }
    }
}

/// What one answer means for the subscription.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct Step {
    /// The answer tells the client something and is sent.
    pub(super) news: bool,
    /// Another page is waiting.
    pub(super) more: bool,
    /// The subscription cannot continue from here.
    pub(super) ended: bool,
}

/// Moves `request` past what `response` delivered.
pub(super) fn advance(request: &mut ClientRequest, response: &ResponseEnvelope) -> Step {
    match (request, &response.result) {
        (
            ClientRequest::Events(EventsRequest::GetSessionEvents {
                after_sequence,
                stream_epoch,
                ..
            }),
            Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                events,
                next_after_sequence,
                stream_epoch: epoch,
            })),
        ) => {
            let delivered = events.iter().map(|event| event.sequence).max();
            // A cursor of another backend instance says nothing about this one.
            if stream_epoch.is_some() && stream_epoch != epoch {
                *after_sequence = None;
            }
            *after_sequence = (*after_sequence).max(delivered).max(*next_after_sequence);
            stream_epoch.clone_from(epoch);
            Step {
                news: !events.is_empty() || next_after_sequence.is_some(),
                more: next_after_sequence.is_some(),
                ended: false,
            }
        }
        (
            ClientRequest::Events(EventsRequest::GetWorkspaceSessionEvents {
                after_sequence,
                stream_epoch,
                ..
            }),
            Ok(ServerResponse::Events(EventsResponse::WorkspaceSessionEvents {
                events,
                sessions,
                latest_sequence,
                next_after_sequence,
                stream_epoch: epoch,
                ..
            })),
        ) => {
            let reached = next_after_sequence.unwrap_or(*latest_sequence);
            *after_sequence = (*after_sequence).max(Some(reached));
            stream_epoch.clone_from(epoch);
            Step {
                news: !events.is_empty() || sessions.is_some() || next_after_sequence.is_some(),
                more: next_after_sequence.is_some(),
                ended: false,
            }
        }
        _ => Step {
            news: true,
            more: false,
            ended: true,
        },
    }
}
