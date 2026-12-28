//! Browser transport and startup configuration for the Loom UI.
//!
//! This module is compiled only for the `wasm32` target. It connects to a
//! running Loom remote backend (`loom-cli --serve`) over a real, in-browser
//! WebSocket transport (no threads, no blocking) and reads page-provided
//! connection settings from the URL query string, since a browser client has
//! no argv or process environment. The actual UI is the same `LoomView` used
//! natively (`crate::view`); this module only supplies the wasm-specific
//! transport it talks through.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use futures_channel::oneshot;
use loom_core::{ErrorCode, LoomError, RequestId};
use loom_model::ModelId;
use loom_protocol::{
    ClientFrame, RequestEnvelope, ResponseEnvelope, decode_event, decode_response,
    encode_client_frame, encode_request,
};
use wasm_bindgen::{JsCast, prelude::*};

use crate::backend_host::EventStream;
use crate::request_gate::RequestGate;
use web_sys::{CloseEvent, MessageEvent, Storage, UrlSearchParams, WebSocket};

const SAVED_CONNECTION_KEY: &str = "loom.bootstrap_connection";
const SAVED_DEFAULT_MODEL_KEY: &str = "loom.default_model";
const FLEET_PROFILE_KEY: &str = "loom.fleet_profile";

/// Configuration read from the page's URL fragment/query string or saved fleet profile.
///
/// Pairing links carry `#join=<url1>,<url2>&enroll=loom_pair_<code>` strictly
/// in the URL `#fragment`, never in the query string. Legacy `?token=` query
/// strings are refused so credentials never leak into server logs or referrers.
pub(crate) struct BrowserOptions {
    remote: String,
    token: String,
    workspace: Option<String>,
    model: Option<ModelId>,
    session: Option<String>,
    demo: bool,
    pairing: Option<loom_core::FleetPairingLink>,
    failover_urls: Vec<String>,
}

impl BrowserOptions {
    pub(crate) fn empty() -> Self {
        Self {
            remote: String::new(),
            token: String::new(),
            workspace: None,
            model: None,
            session: None,
            demo: false,
            pairing: None,
            failover_urls: Vec::new(),
        }
    }

    pub(crate) fn from_connection(
        remote: String,
        token: String,
        workspace: Option<String>,
        model: Option<ModelId>,
        session: Option<String>,
    ) -> Self {
        Self {
            remote,
            token,
            workspace,
            model,
            session,
            demo: false,
            pairing: None,
            failover_urls: Vec::new(),
        }
    }

    pub(crate) fn from_location() -> Result<Self, LoomError> {
        let window = web_sys::window()
            .ok_or_else(|| LoomError::invalid_request("no browser window is available"))?;
        let location = window.location();
        let search = location.search().unwrap_or_default();
        let hash = location.hash().unwrap_or_default();
        let params = UrlSearchParams::new_with_str(&search)
            .map_err(|_| LoomError::invalid_request("could not parse the page's query string"))?;
        let demo = params.get("demo").is_some_and(|value| {
            value.is_empty() || matches!(value.as_str(), "1" | "true" | "yes")
        });
        let session = loom_core::session_parameter(&search);
        if demo {
            return Ok(Self {
                remote: String::new(),
                token: String::new(),
                workspace: None,
                model: Some(ModelId::new("deterministic/demo")),
                session: None,
                demo: true,
                pairing: None,
                failover_urls: Vec::new(),
            });
        }
        // Single-use fleet pairing link in URL `#fragment` (`#join=...&enroll=...`).
        // Strip the fragment immediately before any network call so the secret
        // never lingers in browser history.
        if hash.contains("join=") && hash.contains("enroll=") {
            Self::strip_fragment_from_address();
            let pairing = loom_core::FleetPairingLink::parse(&hash)?;
            let storage = browser_storage()?;
            let saved_model = saved_default_model(&storage)?;
            let remote = pairing.seed_urls.first().cloned().unwrap_or_default();
            return Ok(Self {
                remote,
                token: String::new(),
                workspace: None,
                model: saved_model,
                session,
                demo: false,
                pairing: Some(pairing),
                failover_urls: Vec::new(),
            });
        }
        let query_remote = params.get("remote").unwrap_or_default();
        let query_token = params.get("token").unwrap_or_default();
        if !query_token.is_empty() {
            Self::strip_connection_from_address();
            return Err(LoomError::invalid_request(
                "legacy ?token= links are no longer accepted; pair this browser using a fresh \
                 QR code or #join=...&enroll=... link from Settings -> Workers",
            ));
        }
        let storage = browser_storage()?;
        let saved_model = saved_default_model(&storage)?;
        // Prefer the persisted fleet profile (`loom.fleet_profile`), which
        // carries one device token and all cached worker URLs for failover.
        if query_remote.is_empty()
            && let Some(profile) = load_fleet_profile()
        {
            let urls = profile.candidate_urls(None);
            if let Some((first, rest)) = urls.split_first() {
                return Ok(Self {
                    remote: first.clone(),
                    token: profile.device_token,
                    workspace: None,
                    model: saved_model,
                    session,
                    demo: false,
                    pairing: None,
                    failover_urls: rest.to_vec(),
                });
            }
        }
        let (saved_remote, saved_token) = saved_connection(&storage)?;
        let reuse_saved_token =
            query_remote.is_empty() || saved_remote.as_deref() == Some(query_remote.as_str());
        let remote = if query_remote.is_empty() {
            saved_remote.unwrap_or_default()
        } else {
            query_remote
        };
        let token = if reuse_saved_token {
            saved_token.unwrap_or_default()
        } else if let Some(profile) = load_fleet_profile() {
            profile.device_token
        } else {
            String::new()
        };
        Ok(Self {
            remote,
            token,
            workspace: None,
            model: saved_model,
            session,
            demo: false,
            pairing: None,
            failover_urls: Vec::new(),
        })
    }

    pub(crate) fn pairing(&self) -> Option<&loom_core::FleetPairingLink> {
        self.pairing.as_ref()
    }

    pub(crate) fn failover_urls(&self) -> &[String] {
        &self.failover_urls
    }

    /// Removes the URL `#fragment` from the address bar immediately after
    /// reading a pairing link.
    pub(crate) fn strip_fragment_from_address() {
        let Some(window) = web_sys::window() else {
            return;
        };
        let location = window.location();
        let pathname = location.pathname().unwrap_or_default();
        let search = location.search().unwrap_or_default();
        let address = format!("{pathname}{search}");
        if let Ok(history) = window.history() {
            let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&address));
        }
    }

    pub(crate) fn remote(&self) -> &str {
        &self.remote
    }

    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    pub(crate) fn workspace(&self) -> Option<&str> {
        self.workspace.as_deref()
    }

    pub(crate) fn model(&self) -> Option<&ModelId> {
        self.model.as_ref()
    }

    /// The session the page's `?session=` link named, as written.
    pub(crate) fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    pub(crate) fn demo(&self) -> bool {
        self.demo
    }

    pub(crate) fn is_configured(&self) -> bool {
        // A URL alone is enough: the token is the optional operator credential,
        // and without one the client signs in with GitHub instead.
        !self.remote.trim().is_empty()
    }

    pub(crate) fn persist_connection(&self) -> Result<(), LoomError> {
        let storage = browser_storage()?;
        let value = serde_json::json!({
            "remote": self.remote,
            "token": self.token,
        });
        let serialized = serde_json::to_string(&value).map_err(|error| {
            LoomError::new(
                ErrorCode::Persistence,
                format!("could not encode the bootstrap worker config: {error}"),
                false,
            )
        })?;
        storage
            .set_item(SAVED_CONNECTION_KEY, &serialized)
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::Persistence,
                    format!(
                        "could not save the bootstrap worker config in browser storage: {}",
                        describe_js(&error)
                    ),
                    false,
                )
            })
    }

    /// Takes the worker address and token out of the page's address, keeping
    /// what else it names, so reloading the page does not reconnect to a worker
    /// that was removed.
    pub(crate) fn strip_connection_from_address() {
        let Some(window) = web_sys::window() else {
            return;
        };
        let location = window.location();
        let search = location.search().unwrap_or_default();
        let Ok(params) = UrlSearchParams::new_with_str(&search) else {
            return;
        };
        if params.get("remote").is_none() && params.get("token").is_none() {
            return;
        }
        params.delete("remote");
        params.delete("token");
        let rest: String = params.to_string().into();
        let mut address = location.pathname().unwrap_or_default();
        if !rest.is_empty() {
            address = format!("{address}?{rest}");
        }
        if let Ok(history) = window.history()
            && let Err(error) = history.replace_state_with_url(&JsValue::NULL, "", Some(&address))
        {
            log::warn!(
                "[loom-ui] could not update the page address: {}",
                describe_js(&error)
            );
        }
    }

    /// Forgets the saved startup connection when it names `url`, so a worker
    /// that failed at startup and was removed is not retried on the next load.
    pub(crate) fn forget_connection_for(url: &str) {
        let Ok(storage) = browser_storage() else {
            return;
        };
        let Ok((Some(saved), _)) = saved_connection(&storage) else {
            return;
        };
        if saved.trim().trim_end_matches('/') != url.trim().trim_end_matches('/') {
            return;
        }
        if let Err(error) = storage.remove_item(SAVED_CONNECTION_KEY) {
            log::warn!(
                "[loom-ui] could not forget the saved bootstrap worker config: {}",
                describe_js(&error)
            );
        }
    }

    pub(crate) fn persist_default_model(model: &ModelId) -> Result<(), LoomError> {
        browser_storage()?
            .set_item(SAVED_DEFAULT_MODEL_KEY, model.as_str())
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::Persistence,
                    format!(
                        "could not save the default model in browser storage: {}",
                        describe_js(&error)
                    ),
                    false,
                )
            })
    }
}

fn saved_default_model(storage: &Storage) -> Result<Option<ModelId>, LoomError> {
    storage
        .get_item(SAVED_DEFAULT_MODEL_KEY)
        .map(|model| model.map(ModelId::new))
        .map_err(|error| {
            LoomError::new(
                ErrorCode::Persistence,
                format!(
                    "could not read the saved default model from browser storage: {}",
                    describe_js(&error)
                ),
                false,
            )
        })
}

fn saved_connection(storage: &Storage) -> Result<(Option<String>, Option<String>), LoomError> {
    let serialized = storage.get_item(SAVED_CONNECTION_KEY).map_err(|error| {
        LoomError::new(
            ErrorCode::Persistence,
            format!(
                "could not read the saved bootstrap worker config: {}",
                describe_js(&error)
            ),
            false,
        )
    })?;
    let Some(serialized) = serialized else {
        return Ok((None, None));
    };
    let value: serde_json::Value = serde_json::from_str(&serialized).map_err(|error| {
        LoomError::new(
            ErrorCode::MalformedPayload,
            format!("saved bootstrap worker config is malformed: {error}"),
            false,
        )
    })?;
    let object = value.as_object().ok_or_else(|| {
        LoomError::new(
            ErrorCode::MalformedPayload,
            "saved bootstrap worker config must be a JSON object",
            false,
        )
    })?;
    let remote = object
        .get("remote")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let token = object
        .get("token")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    Ok((remote, token))
}

/// Loads the persisted browser fleet profile (`loom.fleet_profile`).
pub(crate) fn load_fleet_profile() -> Option<crate::fleet_profile::ClientFleetProfile> {
    let storage = browser_storage().ok()?;
    let serialized = storage.get_item(FLEET_PROFILE_KEY).ok().flatten();
    crate::fleet_profile::ClientFleetProfile::parse(serialized.as_deref())
}

/// Persists the browser fleet profile (`loom.fleet_profile`).
pub(crate) fn save_fleet_profile(profile: &crate::fleet_profile::ClientFleetProfile) {
    let Ok(storage) = browser_storage() else {
        return;
    };
    let Some(serialized) = profile.to_json() else {
        return;
    };
    if let Err(error) = storage.set_item(FLEET_PROFILE_KEY, &serialized) {
        log::warn!(
            "[loom-ui] could not save fleet profile in browser storage: {}",
            describe_js(&error)
        );
    }
}

/// Clears the persisted browser fleet profile.
pub(crate) fn clear_fleet_profile() {
    let Ok(storage) = browser_storage() else {
        return;
    };
    let _ = storage.remove_item(FLEET_PROFILE_KEY);
}

/// Returns the single fleet device token if paired in this browser.
pub(crate) fn saved_fleet_device_token() -> Option<String> {
    load_fleet_profile().map(|profile| profile.device_token)
}

pub(crate) fn browser_storage() -> Result<Storage, LoomError> {
    web_sys::window()
        .ok_or_else(|| LoomError::invalid_request("no browser window is available"))?
        .local_storage()
        .map_err(|error| {
            LoomError::new(
                ErrorCode::Persistence,
                format!("could not access browser storage: {}", describe_js(&error)),
                false,
            )
        })?
        .ok_or_else(|| {
            LoomError::new(
                ErrorCode::Persistence,
                "browser local storage is unavailable",
                false,
            )
        })
}

struct SocketState {
    socket: WebSocket,
    ready: bool,
    closed: Option<String>,
    pending: HashMap<RequestId, oneshot::Sender<ResponseEnvelope>>,
    outbox: Vec<Vec<u8>>,
    streams: HashMap<RequestId, futures_channel::mpsc::UnboundedSender<ResponseEnvelope>>,
    close_waiters: Vec<oneshot::Sender<String>>,
}

/// Ends one event subscription when dropped.
pub(crate) struct Subscription {
    state: Rc<RefCell<SocketState>>,
    request_id: RequestId,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut state = self.state.borrow_mut();
        state.streams.remove(&self.request_id);
        if state.closed.is_some() {
            return;
        }
        let cancel = ClientFrame::Cancel {
            request_id: self.request_id,
        };
        if let Ok(frame) = encode_client_frame(&cancel) {
            let _ = state.socket.send_with_u8_array(&frame);
        }
    }
}

/// The bytes of a binary frame.
///
/// A text frame is not a frame this major reads: it would come from a worker of
/// an incompatible major, and the handshake already refuses one.
fn binary_message(event: &MessageEvent) -> Option<Vec<u8>> {
    let buffer = event.data().dyn_into::<js_sys::ArrayBuffer>().ok()?;
    Some(js_sys::Uint8Array::new(&buffer).to_vec())
}

fn fail_all(state: &Rc<RefCell<SocketState>>, reason: &str) {
    let mut state = state.borrow_mut();
    state.ready = false;
    // The first reason explains the loss; a close event that follows a
    // connection given up on keeps it instead of a bare close code.
    if state.closed.is_none() {
        state.closed = Some(reason.to_owned());
    }
    let closed_reason = state.closed.clone().unwrap_or_else(|| reason.to_owned());
    state.outbox.clear();
    state.streams.clear();
    for waiter in state.close_waiters.drain(..) {
        let _ = waiter.send(closed_reason.clone());
    }
    for (request_id, sender) in state.pending.drain() {
        let _ = sender.send(ResponseEnvelope::failure(
            request_id,
            LoomError::new(ErrorCode::RequestCancelled, reason.to_owned(), true),
        ));
    }
}

/// A real WebSocket connection to a Loom remote backend, driven entirely by
/// the browser's event loop (no threads, no blocking).
#[derive(Clone)]
pub(crate) struct BrowserConnection {
    state: Rc<RefCell<SocketState>>,
    secure_for_secrets: bool,
    // The socket's callbacks borrow these closures for their lifetime; they
    // must stay alive as long as the connection does.
    _on_open: Rc<Closure<dyn FnMut(web_sys::Event)>>,
    _on_message: Rc<Closure<dyn FnMut(MessageEvent)>>,
    _on_error: Rc<Closure<dyn FnMut(web_sys::Event)>>,
    _on_close: Rc<Closure<dyn FnMut(CloseEvent)>>,
    /// Holds requests past the listener's in-flight limit locally, so they
    /// wait instead of being refused with `Backpressure`.
    gate: RequestGate,
}

impl BrowserConnection {
    pub(crate) fn connect(remote: &str, token: &str) -> Result<Self, LoomError> {
        let protocols = js_sys::Array::new();
        for protocol in crate::connection::browser_subprotocols(token) {
            protocols.push(&JsValue::from_str(&protocol));
        }
        let socket = WebSocket::new_with_str_sequence(remote, &protocols).map_err(|_| {
            LoomError::new(
                ErrorCode::InvalidRequest,
                "could not open a worker WebSocket; check the ws:// or wss:// URL and path",
                false,
            )
        })?;
        // Frames are binary MessagePack, so a text message would mean a worker
        // from an incompatible major; reading binary always is what makes the
        // mismatch visible instead of silent.
        socket.set_binary_type(web_sys::BinaryType::Arraybuffer);
        let state = Rc::new(RefCell::new(SocketState {
            socket: socket.clone(),
            ready: false,
            closed: None,
            pending: HashMap::new(),
            outbox: Vec::new(),
            streams: HashMap::new(),
            close_waiters: Vec::new(),
        }));

        let open_state = state.clone();
        let on_open = Closure::<dyn FnMut(_)>::new(move |_event: web_sys::Event| {
            let mut state = open_state.borrow_mut();
            state.ready = true;
            let outbox = std::mem::take(&mut state.outbox);
            for frame in outbox {
                let _ = state.socket.send_with_u8_array(&frame);
            }
        });
        socket.set_onopen(Some(on_open.as_ref().unchecked_ref()));

        let message_state = state.clone();
        let on_message = Closure::<dyn FnMut(_)>::new(move |event: MessageEvent| {
            let Some(bytes) = binary_message(&event) else {
                return;
            };
            if let Ok(response) = decode_response(&bytes) {
                let mut state = message_state.borrow_mut();
                if let Some(stream) = state.streams.get(&response.request_id) {
                    let _ = stream.unbounded_send(response);
                    return;
                }
                if let Some(sender) = state.pending.remove(&response.request_id) {
                    let _ = sender.send(response);
                }
                return;
            }
            // Unprompted event frames use their own codec; decoding them here
            // keeps a malformed one from being reported as a response error.
            let _ = decode_event(&bytes);
        });
        socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        let error_state = state.clone();
        let on_error = Closure::<dyn FnMut(_)>::new(move |_event: web_sys::Event| {
            fail_all(&error_state, "the WebSocket connection reported an error");
        });
        socket.set_onerror(Some(on_error.as_ref().unchecked_ref()));

        let close_state = state.clone();
        let on_close = Closure::<dyn FnMut(_)>::new(move |event: CloseEvent| {
            let reason = if event.reason().is_empty() {
                format!("the connection closed (code {})", event.code())
            } else {
                format!("the connection closed: {}", event.reason())
            };
            fail_all(&close_state, &reason);
        });
        socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));

        Ok(Self {
            state,
            secure_for_secrets: crate::connection::remote_url_is_secure_for_secrets(remote),
            _on_open: Rc::new(on_open),
            _on_message: Rc::new(on_message),
            _on_error: Rc::new(on_error),
            _on_close: Rc::new(on_close),
            gate: RequestGate::default(),
        })
    }

    pub(crate) fn secure_for_secrets(&self) -> bool {
        self.secure_for_secrets
    }

    /// The reason this connection is closed, if it has been closed.
    ///
    /// The browser transport is single-use: once `onclose`/`onerror` fires the
    /// socket cannot be reopened, so the view replaces it seamlessly in place
    /// instead of silently failing every later request.
    pub(crate) fn closed_reason(&self) -> Option<String> {
        self.state.borrow().closed.clone()
    }

    /// Resolves with the close reason as soon as the underlying WebSocket
    /// closes or errors, so the view can start reconnecting immediately even
    /// while idle.
    pub(crate) async fn wait_closed(&self) -> Option<String> {
        let receiver = {
            let mut state = self.state.borrow_mut();
            if let Some(reason) = state.closed.clone() {
                return Some(reason);
            }
            let (sender, receiver) = oneshot::channel();
            state.close_waiters.push(sender);
            receiver
        };
        receiver.await.ok()
    }

    /// Sends a request and awaits its matching response. Requests issued
    /// before the socket finishes opening are queued and flushed on open, and
    /// requests past the listener's in-flight limit wait for a free slot.
    pub(crate) async fn request(&self, request: RequestEnvelope) -> ResponseEnvelope {
        let request_id = request.request_id;
        let _permit = self.gate.admit(&request.request).await;
        let frame = match encode_request(&request) {
            Ok(frame) => frame,
            Err(error) => {
                return ResponseEnvelope::failure(
                    request_id,
                    LoomError::new(
                        ErrorCode::MalformedPayload,
                        format!("could not encode request: {error}"),
                        false,
                    ),
                );
            }
        };

        // A request the worker refused at its in-flight limit was never
        // started, so sending it again is safe. The worker can hold more slots
        // than this gate counts: a request it answered at its deadline keeps
        // its slot until the work behind it finishes.
        let mut delays = BACKPRESSURE_RETRY_DELAYS.iter();
        loop {
            let response = self.send_once(&request, &frame).await;
            let refused = matches!(
                &response.result,
                Err(error) if error.code == ErrorCode::Backpressure
            );
            match delays.next() {
                Some(delay) if refused => {
                    log::debug!(
                        "[loom-ui] request {request_id} was refused at the worker's in-flight \
                         limit; retrying in {} ms",
                        delay.as_millis()
                    );
                    if !pause(*delay).await {
                        return response;
                    }
                }
                _ => return response,
            }
        }
    }

    /// Subscribes to an events request on a worker that can push its answers.
    pub(crate) fn subscribe(&self, request: RequestEnvelope) -> Option<EventStream> {
        let request_id = request.request_id;
        let mut state = self.state.borrow_mut();
        if !state.ready || state.closed.is_some() {
            return None;
        }
        let frame = encode_client_frame(&ClientFrame::Subscribe(Box::new(request))).ok()?;
        let (sender, answers) = futures_channel::mpsc::unbounded();
        state.socket.send_with_u8_array(&frame).ok()?;
        state.streams.insert(request_id, sender);
        Some(EventStream {
            answers,
            _subscription: Subscription {
                state: self.state.clone(),
                request_id,
            },
        })
    }

    /// Sends one encoded request and awaits its answer or its deadline.
    async fn send_once(&self, request: &RequestEnvelope, frame: &[u8]) -> ResponseEnvelope {
        let request_id = request.request_id;
        let receiver = {
            let mut state = self.state.borrow_mut();
            if let Some(reason) = state.closed.clone() {
                return ResponseEnvelope::failure(
                    request_id,
                    LoomError::new(ErrorCode::RequestCancelled, reason, true),
                );
            }
            let (reply, receiver) = oneshot::channel();
            state.pending.insert(request_id, reply);
            if state.ready {
                let _ = state.socket.send_with_u8_array(frame);
            } else {
                state.outbox.push(frame.to_vec());
            }
            receiver
        };

        // The deadline starts once the request is sent, not while it waits for
        // a slot. A phone's browser can leave a half-open socket behind after
        // it suspends the tab: nothing reports a close, and without a bound the
        // request would wait forever and keep its slot.
        let deadline = request.request.client_timeout();
        match answer_within(receiver, deadline).await {
            Some(Ok(response)) => response,
            Some(Err(_)) => ResponseEnvelope::failure(
                request_id,
                LoomError::new(
                    ErrorCode::RequestCancelled,
                    "the browser connection closed before answering",
                    true,
                ),
            ),
            None => {
                let reason = unanswered_reason(deadline);
                log::warn!("[loom-ui] request {request_id}: {reason}");
                // The worker answers or abandons every request well before
                // this deadline, so the socket is treated as lost: pending
                // requests fail, and the view reconnects on its next check.
                fail_all(&self.state, &reason);
                let _ = self.state.borrow().socket.close();
                ResponseEnvelope::failure(
                    request_id,
                    LoomError::new(ErrorCode::DeadlineExceeded, reason, true),
                )
            }
        }
    }

    pub(crate) fn close(&self) -> Result<(), LoomError> {
        let state = self.state.borrow_mut();
        state.socket.set_onopen(None);
        state.socket.set_onmessage(None);
        state.socket.set_onerror(None);
        state.socket.set_onclose(None);
        let result = state.socket.close();
        drop(state);
        fail_all(
            &self.state,
            "the browser connection was closed by the client",
        );
        result.map_err(|error| {
            LoomError::new(
                ErrorCode::RequestCancelled,
                format!(
                    "could not close the browser connection: {}",
                    describe_js(&error)
                ),
                true,
            )
        })
    }
}

/// How long a request refused at the worker's in-flight limit waits before
/// each new attempt: about 30 s in total, the worker's own request deadline,
/// by which a slot held by abandoned work has normally been freed.
const BACKPRESSURE_RETRY_DELAYS: [std::time::Duration; 10] = {
    use std::time::Duration;
    [
        Duration::from_millis(250),
        Duration::from_millis(500),
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(3),
        Duration::from_secs(4),
        Duration::from_secs(4),
        Duration::from_secs(5),
        Duration::from_secs(5),
        Duration::from_secs(5),
    ]
};

/// Waits for `delay`. Returns `false` when no browser timer could be
/// scheduled, so the caller stops instead of retrying at once.
async fn pause(delay: std::time::Duration) -> bool {
    let millis = i32::try_from(delay.as_millis()).unwrap_or(i32::MAX);
    let (sender, receiver) = oneshot::channel::<()>();
    let callback = Closure::once(move || {
        let _ = sender.send(());
    });
    let Some(window) = web_sys::window() else {
        return false;
    };
    if window
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            callback.as_ref().unchecked_ref(),
            millis,
        )
        .is_err()
    {
        return false;
    }
    let _ = receiver.await;
    true
}

/// Why a request that outlived its deadline failed.
fn unanswered_reason(deadline: std::time::Duration) -> String {
    format!(
        "the worker did not answer within {} s, so the connection is treated as lost",
        deadline.as_secs()
    )
}

/// Waits for `receiver` until `deadline` elapses; `None` means it elapsed
/// first. When no browser timer can be scheduled, the answer is awaited
/// without a bound, as before the deadline existed.
async fn answer_within(
    mut receiver: oneshot::Receiver<ResponseEnvelope>,
    deadline: std::time::Duration,
) -> Option<Result<ResponseEnvelope, oneshot::Canceled>> {
    use std::future::Future;

    let millis = i32::try_from(deadline.as_millis()).unwrap_or(i32::MAX);
    let (timeout_sender, timeout_receiver) = oneshot::channel::<()>();
    let timeout_callback = Closure::once(move || {
        let _ = timeout_sender.send(());
    });
    let Some(window) = web_sys::window() else {
        log::warn!("[loom-ui] no browser window to time a request; waiting without a deadline");
        return Some(receiver.await);
    };
    let Ok(handle) = window.set_timeout_with_callback_and_timeout_and_arguments_0(
        timeout_callback.as_ref().unchecked_ref(),
        millis,
    ) else {
        log::warn!("[loom-ui] could not schedule a request deadline; waiting without one");
        return Some(receiver.await);
    };
    let mut timeout_receiver = timeout_receiver;
    let result = std::future::poll_fn(|cx| {
        if let std::task::Poll::Ready(answer) = std::pin::Pin::new(&mut receiver).poll(cx) {
            return std::task::Poll::Ready(Some(answer));
        }
        if std::pin::Pin::new(&mut timeout_receiver)
            .poll(cx)
            .is_ready()
        {
            return std::task::Poll::Ready(None);
        }
        std::task::Poll::Pending
    })
    .await;
    // Cancel the timer so its callback, and the closure behind it, is released.
    window.clear_timeout_with_handle(handle);
    drop(timeout_callback);
    result
}

pub(crate) fn describe_js(value: &JsValue) -> String {
    value
        .as_string()
        .or_else(|| js_sys::Error::from(value.clone()).message().as_string())
        .unwrap_or_else(|| "unknown error".to_owned())
}

/// Synchronizes the browser's `<meta name="theme-color">`, `color-scheme`, and
/// `body` background color with Loom's active theme so notches, safe-area
/// insets, and the mobile browser chrome match in-app theme overrides.
pub(crate) fn sync_browser_chrome_theme(dark: bool, background_hex: &str) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Some(document) = window.document() else {
        return;
    };
    let scheme = if dark { "dark" } else { "light" };
    if let Some(root) = document.document_element()
        && let Ok(html) = root.dyn_into::<web_sys::HtmlElement>()
    {
        let style = html.style();
        let _ = style.set_property("color-scheme", scheme);
        let _ = style.set_property("background", background_hex);
    }
    if let Some(body) = document.body() {
        let style = body.style();
        let _ = style.set_property("color-scheme", scheme);
        let _ = style.set_property("background", background_hex);
    }
    if let Ok(Some(meta)) = document.query_selector("meta[name='theme-color'][data-loom-active]") {
        let _ = meta.set_attribute("content", background_hex);
    } else if let Some(head) = document.head()
        && let Ok(meta) = document.create_element("meta")
    {
        let _ = meta.set_attribute("name", "theme-color");
        let _ = meta.set_attribute("data-loom-active", "1");
        let _ = meta.set_attribute("content", background_hex);
        let _ = head.append_child(&meta);
    }
}

/// Coordinates the browser History API with dismissible mobile overlays so a
/// hardware back press or edge swipe-back closes an open drawer, inspector,
/// dialog, or Settings pane instead of navigating away from Loom.
pub(crate) struct BrowserBackGuard {
    state: Rc<RefCell<BrowserBackState>>,
    listener: Closure<dyn FnMut(web_sys::PopStateEvent)>,
}

#[derive(Default)]
struct BrowserBackState {
    sentinel_pushed: bool,
    suppress_next_popstate: bool,
}

impl BrowserBackGuard {
    pub(crate) fn install(on_back: impl FnMut() + 'static) -> Option<Self> {
        let window = web_sys::window()?;
        let state = Rc::new(RefCell::new(BrowserBackState::default()));
        let listener_state = state.clone();
        let mut on_back = on_back;
        let listener = Closure::<dyn FnMut(web_sys::PopStateEvent)>::new(move |_| {
            let mut guard = listener_state.borrow_mut();
            if guard.suppress_next_popstate {
                guard.suppress_next_popstate = false;
                return;
            }
            guard.sentinel_pushed = false;
            drop(guard);
            on_back();
        });
        window
            .add_event_listener_with_callback("popstate", listener.as_ref().unchecked_ref())
            .ok()?;
        Some(Self { state, listener })
    }

    /// Ensures a history sentinel exists whenever at least one dismissible
    /// surface is open, and pops it cleanly when the last surface closes via
    /// the UI instead of the browser back button.
    pub(crate) fn sync(&self, has_surface: bool) {
        let Some(window) = web_sys::window() else {
            return;
        };
        let Ok(history) = window.history() else {
            return;
        };
        let mut guard = self.state.borrow_mut();
        if has_surface && !guard.sentinel_pushed {
            if history
                .push_state_with_url(&JsValue::from_str("loom-overlay"), "", None)
                .is_ok()
            {
                guard.sentinel_pushed = true;
            }
        } else if !has_surface && guard.sentinel_pushed {
            guard.sentinel_pushed = false;
            guard.suppress_next_popstate = true;
            if history.back().is_err() {
                guard.suppress_next_popstate = false;
            }
        }
    }
}

impl Drop for BrowserBackGuard {
    fn drop(&mut self) {
        if let Some(window) = web_sys::window() {
            let _ = window.remove_event_listener_with_callback(
                "popstate",
                self.listener.as_ref().unchecked_ref(),
            );
        }
    }
}

/// Observes the browser's `online` event so a network handoff (Wi-Fi/cellular
/// switch, laptop wake, or Tailscale reconnect) triggers immediate worker
/// recovery instead of waiting for the reconnect backoff timer.
pub(crate) struct BrowserOnlineGuard {
    listener: Closure<dyn FnMut(web_sys::Event)>,
}

impl BrowserOnlineGuard {
    pub(crate) fn install(mut on_online: impl FnMut() + 'static) -> Option<Self> {
        let window = web_sys::window()?;
        let listener = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            on_online();
        });
        window
            .add_event_listener_with_callback("online", listener.as_ref().unchecked_ref())
            .ok()?;
        Some(Self { listener })
    }
}

impl Drop for BrowserOnlineGuard {
    fn drop(&mut self) {
        if let Some(window) = web_sys::window() {
            let _ = window.remove_event_listener_with_callback(
                "online",
                self.listener.as_ref().unchecked_ref(),
            );
        }
    }
}
