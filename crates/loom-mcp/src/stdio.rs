//! Stdio transport: newline-delimited JSON-RPC over stdin/stdout.
//!
//! Stdout carries both the response to a request and a notification, because it
//! is this transport's server-to-client stream. A notification is written when a
//! followed session blocks or reaches a terminal state.

use std::sync::Arc;

use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::config::AppState;
use crate::jsonrpc::{self, ClientContext};

/// The MCP session name stdio serves: one local process is one session, because
/// the transport carries exactly one client.
pub const STDIO_SESSION: &str = "stdio";

/// Serves MCP over stdin/stdout until the input closes. Stdio trusts the local
/// caller: the bearer-token check belongs to the HTTP listener, because a local
/// process that can launch this binary can already read the token file.
pub async fn serve(state: Arc<AppState>) -> Result<(), String> {
    let reader = BufReader::new(tokio::io::stdin());
    let writer = tokio::io::stdout();
    serve_io(state, reader, writer).await
}

async fn serve_io<R, W>(state: Arc<AppState>, mut reader: R, writer: W) -> Result<(), String>
where
    R: AsyncBufRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    // One queue feeds stdout, so a response and a notification can never
    // interleave inside a line.
    let (tx, rx) = mpsc::unbounded_channel::<Value>();
    let client = ClientContext::new(STDIO_SESSION);
    let sink = state.hub.connect(STDIO_SESSION, tx.clone());
    let writer = tokio::spawn(write_loop(rx, writer));
    let result = read_loop(state, &client, &mut reader, &tx).await;
    drop(tx);
    // Dropping the sink detaches stdio, so a watcher that outlives the reader
    // cannot publish into a queue nobody drains.
    drop(sink);
    let _ = writer.await;
    result
}

async fn read_loop<R>(
    state: Arc<AppState>,
    client: &ClientContext,
    reader: &mut R,
    out: &mpsc::UnboundedSender<Value>,
) -> Result<(), String>
where
    R: AsyncBufRead + Unpin,
{
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .await
            .map_err(|error| format!("could not read stdio: {error}"))?;
        if read == 0 {
            return Ok(());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(trimmed) {
            Ok(message) => message,
            Err(_) => continue,
        };
        if let Some(response) = jsonrpc::handle_message_with(state.as_ref(), client, &message).await
        {
            let _ = out.send(response);
        }
    }
}

async fn write_loop<W>(mut rx: mpsc::UnboundedReceiver<Value>, mut writer: W)
where
    W: AsyncWrite + Unpin,
{
    while let Some(message) = rx.recv().await {
        let mut bytes = message.to_string();
        bytes.push('\n');
        if writer.write_all(bytes.as_bytes()).await.is_err() {
            return;
        }
        if writer.flush().await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Secret};
    use serde_json::json;
    use std::time::Duration;
    use tokio::io::{AsyncWriteExt, BufReader};

    fn state() -> Arc<AppState> {
        Arc::new(AppState::new(Config {
            connect: "ws://127.0.0.1:1/ws".to_owned(),
            token: Secret::new("token".to_owned()).unwrap(),
            ca_file: None,
            allow_insecure_remote: false,
            max_frame_bytes: None,
            bind: "127.0.0.1:8766".parse().unwrap(),
            tls: None,
            read_only: false,
            allow_mutating: false,
            allowed_hosts: Vec::new(),
        }))
    }

    async fn read_line(
        reader: &mut BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    ) -> Value {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("stdio wrote a line")
            .expect("readable line");
        serde_json::from_str(line.trim()).expect("a JSON-RPC line")
    }

    #[tokio::test]
    async fn stdio_answers_valid_lines_and_skips_garbage() {
        let (client, server) = tokio::io::duplex(4096);
        let (client_read, mut client_write) = tokio::io::split(client);
        let (server_read, server_write) = tokio::io::split(server);
        let mut client_reader = BufReader::new(client_read);
        let task = tokio::spawn(serve_io(state(), BufReader::new(server_read), server_write));

        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
        client_write
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(5), client_reader.read_line(&mut line))
            .await
            .expect("stdio response arrived")
            .expect("readable response line");
        let response: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(response["id"], 1);
        assert_eq!(response["result"], json!({}));

        client_write.write_all(b"{not json}\n").await.unwrap();
        client_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n")
            .await
            .unwrap();
        line.clear();
        tokio::time::timeout(Duration::from_secs(5), client_reader.read_line(&mut line))
            .await
            .expect("second response arrived")
            .expect("readable second line");
        let response: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(response["id"], 2);
        assert_eq!(response["result"], json!({}));

        client_write.shutdown().await.unwrap();
        drop(client_write);
        drop(client_reader);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("stdio task exits after EOF")
            .expect("stdio task joined")
            .expect("stdio task exited cleanly");
    }

    #[tokio::test]
    async fn stdio_writes_a_notification_onto_the_same_stream() {
        let state = state();
        let (client, server) = tokio::io::duplex(8192);
        let (client_read, mut client_write) = tokio::io::split(client);
        let (server_read, server_write) = tokio::io::split(server);
        let mut client_reader = BufReader::new(client_read);
        let task = tokio::spawn(serve_io(
            Arc::clone(&state),
            BufReader::new(server_read),
            server_write,
        ));

        // A response proves the sink is attached, which is what a notification
        // needs; the notification then arrives on the same stdout stream.
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
        client_write
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let response = read_line(&mut client_reader).await;
        assert_eq!(response["id"], 1);
        assert!(state.hub.is_connected(STDIO_SESSION));

        state.hub.publish(
            STDIO_SESSION,
            &crate::notify::terminal_notification(
                &json!({ "state": "completed", "terminal": true }),
            ),
        );
        let notification = read_line(&mut client_reader).await;
        assert_eq!(notification["method"], "notifications/message");
        assert_eq!(notification["params"]["data"]["event"], "terminal");
        assert!(notification.get("id").is_none());

        // The stdio session can follow a session by subscribing to its events
        // resource, and it is marked as following it afterwards.
        let subscribe = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "resources/subscribe",
            "params": { "uri": "loom://sessions/08bb3935/events" },
        });
        client_write
            .write_all(format!("{subscribe}\n").as_bytes())
            .await
            .unwrap();
        let response = read_line(&mut client_reader).await;
        assert_eq!(response["id"], 2);
        assert_eq!(response["result"], json!({}));
        assert_eq!(
            state.hub.followed(STDIO_SESSION),
            vec!["08bb3935".to_owned()]
        );

        client_write.shutdown().await.unwrap();
        drop(client_write);
        drop(client_reader);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("stdio task exits after EOF")
            .expect("stdio task joined")
            .expect("stdio task exited cleanly");
    }
}
