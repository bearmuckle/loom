//! Native WebSocket client transport for a Loom worker.
//!
//! Re-exports the shared implementation from `loom_protocol::ws_client` so
//! `loom-local` and `loom-server` never drift in TLS trust, frame limits,
//! keepalive pings, or pre-login handshake handling.

pub use loom_protocol::ws_client::{
    DEFAULT_MAX_FRAME_BYTES, MAX_FRAME_BYTES_ENV, WEBSOCKET_TLS_SUPPORTED, WebSocketConnection,
    WebSocketTransport, frame_too_large_error, remote_url_is_secure_for_secrets,
    resolve_max_frame_bytes, socket_error, text_frame_error,
};

#[cfg(test)]
mod tests {
    use std::{io, sync::Arc, time::Duration};

    use futures_util::StreamExt;
    use loom_core::{ErrorCode, LoomError, RequestId};
    use loom_protocol::{
        ClientRequest, ControlRequest, RequestEnvelope, ResponseEnvelope, encode_response,
        ws_client::{
            MAX_FRAME_BYTES_FLAG, OversizedFrameAction, apply_bearer_token, client_tls_config,
            insecure_remote_host, oversized_inbound_frame_action, websocket_connect_error,
        },
    };
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::{
        Error as TungsteniteError,
        client::IntoClientRequest,
        http::header::{AUTHORIZATION, SEC_WEBSOCKET_PROTOCOL},
    };

    use super::*;

    /// A worker that accepts the socket and then either keeps reading it, which
    /// answers pings, or goes silent like a socket lost to a network change.
    async fn quiet_worker(
        keeps_reading: bool,
    ) -> (WebSocketConnection, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let worker = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_hdr_async(
                stream,
                |_: &tokio_tungstenite::tungstenite::handshake::server::Request,
                 mut response: tokio_tungstenite::tungstenite::handshake::server::Response| {
                    response.headers_mut().insert(
                        SEC_WEBSOCKET_PROTOCOL,
                        loom_protocol::WIRE_SUBPROTOCOL.parse().unwrap(),
                    );
                    Ok(response)
                },
            )
            .await
            .unwrap();
            if keeps_reading {
                while let Some(Ok(_)) = socket.next().await {}
            } else {
                std::future::pending::<()>().await;
            }
        });
        let mut connection = WebSocketTransport::new(url, "token")
            .connect()
            .await
            .unwrap();
        connection.set_keepalive_timings(Duration::from_millis(50), Duration::from_millis(500));
        (connection, worker)
    }

    fn any_request() -> RequestEnvelope {
        RequestEnvelope::new(loom_protocol::ClientRequest::Workspace(
            loom_protocol::WorkspaceRequest::ListWorkspaces,
        ))
    }

    #[tokio::test]
    async fn a_socket_that_stops_responding_is_reported_as_a_lost_connection() {
        let (mut connection, worker) = quiet_worker(false).await;

        let error = timeout(Duration::from_secs(10), connection.request(any_request()))
            .await
            .expect("the client gives the socket up")
            .unwrap_err();

        assert_eq!(error.code, ErrorCode::RequestCancelled);
        assert!(error.message.contains("stopped responding"), "{error:?}");
        worker.abort();
    }

    #[tokio::test]
    async fn a_slow_worker_that_answers_pings_is_not_given_up_on() {
        let (mut connection, worker) = quiet_worker(true).await;

        let waited = timeout(Duration::from_secs(2), connection.request(any_request())).await;

        assert!(waited.is_err(), "still waiting for the answer: {waited:?}");
        worker.abort();
    }

    const TEST_CA_PEM: &[u8] = include_bytes!("../../loom-server/tests/fixtures/tls/ca-cert.pem");

    #[test]
    fn the_frame_limit_resolves_from_a_flag_then_the_environment() {
        assert_eq!(
            resolve_max_frame_bytes(None, None).unwrap(),
            DEFAULT_MAX_FRAME_BYTES
        );
        assert_eq!(resolve_max_frame_bytes(Some(" 8192 "), None).unwrap(), 8192);
        assert_eq!(resolve_max_frame_bytes(None, Some("4096")).unwrap(), 4096);
        assert_eq!(
            resolve_max_frame_bytes(Some("8192"), Some("4096")).unwrap(),
            8192
        );
        let error = resolve_max_frame_bytes(None, Some("many")).unwrap_err();
        assert!(error.message.contains(MAX_FRAME_BYTES_ENV), "{error}");
        let error = resolve_max_frame_bytes(Some("0"), None).unwrap_err();
        assert!(error.message.contains(MAX_FRAME_BYTES_FLAG), "{error}");
        assert!(
            WebSocketTransport::new("ws://127.0.0.1:1/ws", "token")
                .with_max_frame_bytes(0)
                .is_err()
        );
    }

    #[test]
    fn oversized_inbound_frames_fail_only_the_request_they_answer() {
        let awaited = RequestId::new();
        let response = encode_response(&ResponseEnvelope::failure(
            awaited,
            LoomError::invalid_request("await"),
        ))
        .unwrap();
        assert_eq!(
            oversized_inbound_frame_action(&response, awaited),
            OversizedFrameAction::FailAwaitedRequest
        );
        assert_eq!(
            oversized_inbound_frame_action(&response, RequestId::new()),
            OversizedFrameAction::Drain
        );
        assert_eq!(
            oversized_inbound_frame_action(b"{not-json", awaited),
            OversizedFrameAction::Drain
        );
    }

    #[test]
    fn an_empty_token_sends_no_credential() {
        let handshake = |token: &str| {
            let mut request = "ws://127.0.0.1:1/ws".into_client_request().unwrap();
            apply_bearer_token(&mut request, token).unwrap();
            request
        };
        assert!(
            !handshake("").headers().contains_key(AUTHORIZATION),
            "an unsigned upgrade must carry no Authorization header"
        );
        assert_eq!(
            handshake("worker-secret").headers()[AUTHORIZATION],
            "Bearer worker-secret"
        );
        let mut invalid = "ws://127.0.0.1:1/ws".into_client_request().unwrap();
        let error = apply_bearer_token(&mut invalid, "bad\nheader").unwrap_err();
        assert!(error.message.contains("invalid characters"), "{error}");
    }

    #[test]
    fn plaintext_remote_hosts_need_the_insecure_opt_in() {
        assert_eq!(
            insecure_remote_host("ws://worker.example:8765/ws").as_deref(),
            Some("worker.example")
        );
        assert_eq!(insecure_remote_host("wss://worker.example/ws"), None);
        assert_eq!(insecure_remote_host("ws://localhost:8765/ws"), None);
        assert_eq!(insecure_remote_host("ws://[::1]:8765/ws"), None);
        assert_eq!(insecure_remote_host("not a websocket URL"), None);
    }

    #[test]
    fn connect_errors_are_classified() {
        for (message, code) in [
            ("timed out", ErrorCode::DeadlineExceeded),
            ("connection refused", ErrorCode::ProviderUnavailable),
            ("unexpected network failure", ErrorCode::Internal),
        ] {
            assert_eq!(
                websocket_connect_error(TungsteniteError::Io(io::Error::other(message))).code,
                code
            );
        }
        let disabled = websocket_connect_error(TungsteniteError::Url(
            tokio_tungstenite::tungstenite::error::UrlError::TlsFeatureNotEnabled,
        ));
        assert!(disabled.message.contains("without TLS support"));
        let issuer = websocket_connect_error(TungsteniteError::Io(io::Error::other(
            "invalid peer certificate: UnknownIssuer",
        )));
        assert!(issuer.message.contains("TLS handshake"), "{issuer}");
    }

    #[test]
    fn ca_certificates_are_validated() {
        assert!(client_tls_config(TEST_CA_PEM).is_ok());
        assert!(client_tls_config(b"").is_err());
        let transport = WebSocketTransport::new("wss://worker.example/ws", "token")
            .with_ca_certificate_pem(TEST_CA_PEM)
            .unwrap();
        assert!(format!("{transport:?}").contains("<redacted>"));
        assert!(!format!("{transport:?}").contains("token\""));
    }

    /// Requests, oversized frames, events, and close against a real server.
    #[test]
    fn requests_round_trip_against_a_real_server() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let auth = Arc::new(loom_server::AuthTokenStore::new());
            let token = auth
                .insert("transport-test", loom_server::AuthorizationScope::all())
                .unwrap();
            let server = loom_server::RemoteServer::new(
                loom_server::InProcessBackend::new(),
                auth,
                loom_server::RemoteServerConfig::local_ephemeral(),
            )
            .bind()
            .await
            .unwrap();
            let request = || {
                RequestEnvelope::new(ClientRequest::Control(ControlRequest::DiscoverCapabilities))
            };

            let denied = WebSocketTransport::new(server.websocket_url(), "wrong")
                .connect()
                .await
                .err()
                .expect("a wrong token must be refused");
            assert_eq!(denied.code, ErrorCode::AuthenticationFailed);

            let mut connection = WebSocketTransport::new(server.websocket_url(), &token.token)
                .connect()
                .await
                .unwrap();
            assert!(connection.secure_for_secrets());
            assert!(connection.request(request()).await.unwrap().result.is_ok());
            connection.close().await.unwrap();

            let mut small = WebSocketTransport::new(server.websocket_url(), &token.token)
                .with_max_frame_bytes(256)
                .unwrap()
                .connect()
                .await
                .unwrap();
            let error = small.request(request()).await.unwrap_err();
            assert_eq!(error.code, ErrorCode::PayloadTooLarge);
            server.stop().await.unwrap();
        });
    }

    #[test]
    fn remote_url_is_secure_for_secrets_accepts_wss_and_loopback_only() {
        assert_eq!(
            remote_url_is_secure_for_secrets("wss://worker.example/ws"),
            WEBSOCKET_TLS_SUPPORTED
        );
        assert!(remote_url_is_secure_for_secrets("ws://localhost:8080/ws"));
        assert!(remote_url_is_secure_for_secrets("ws://LOCALHOST:8080/ws"));
        assert!(remote_url_is_secure_for_secrets("ws://127.0.0.1:8765/ws"));
        assert!(remote_url_is_secure_for_secrets("ws://[::1]:8765/ws"));
        assert!(!remote_url_is_secure_for_secrets("ws://worker.example/ws"));
        assert!(!remote_url_is_secure_for_secrets("ws://100.64.0.1:8765/ws"));
        assert!(!remote_url_is_secure_for_secrets(
            "ws://user:pass@localhost/ws"
        ));
        assert!(!remote_url_is_secure_for_secrets(
            "wss://user:pass@worker.example/ws"
        ));
        assert!(!remote_url_is_secure_for_secrets("wss:///ws"));
        assert!(!remote_url_is_secure_for_secrets("http://127.0.0.1:8765"));
        assert!(!remote_url_is_secure_for_secrets("ws://[::1"));
    }
}
