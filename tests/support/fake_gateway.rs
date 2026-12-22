//! Gateway Discord tiruan untuk test: server WebSocket di 127.0.0.1 pada port acak. Test memegang
//! kendali penuh atas setiap koneksi: apa yang dikirim, kapan ditutup, dan heartbeat mana yang
//! dibalas.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

/// Long enough that only a hang fails a test, never a slow machine.
const PATIENCE: Duration = Duration::from_secs(20);

/// A heartbeat interval no test lives to see the end of.
pub const NO_HEARTBEAT: u64 = 600_000;

pub struct FakeGateway {
    listener: TcpListener,
}

impl FakeGateway {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake Gateway");
        Self { listener }
    }

    pub fn url(&self) -> String {
        format!(
            "ws://{}",
            self.listener.local_addr().expect("fake Gateway address")
        )
    }

    /// The bot's next connection.
    pub async fn accept(&self) -> Connection {
        tokio::time::timeout(PATIENCE, self.accept_now())
            .await
            .expect("the bot should connect")
    }

    /// True when the bot opens a connection within `window`.
    pub async fn connected_within(&self, window: Duration) -> bool {
        tokio::time::timeout(window, self.listener.accept())
            .await
            .is_ok()
    }

    /// Takes the bot's next connection and cuts it before the WebSocket handshake.
    pub async fn refuse(&self) {
        tokio::time::timeout(PATIENCE, self.listener.accept())
            .await
            .expect("the bot should connect")
            .expect("accept");
    }

    async fn accept_now(&self) -> Connection {
        let (stream, _) = self.listener.accept().await.expect("accept");
        let mut path = String::new();
        #[allow(clippy::result_large_err)] // the signature tungstenite asks for
        let remember_path = |request: &Request, response: Response| {
            path = request.uri().to_string();
            Ok::<_, ErrorResponse>(response)
        };
        let ws = accept_hdr_async(stream, remember_path)
            .await
            .expect("WebSocket handshake");
        Connection { ws, path }
    }
}

/// One connection from the bot. Dropping it cuts the connection without a close frame.
pub struct Connection {
    ws: WebSocketStream<TcpStream>,
    /// Path and query the bot connected to.
    pub path: String,
}

impl Connection {
    pub async fn send(&mut self, payload: Value) {
        self.ws
            .send(Message::Text(payload.to_string().into()))
            .await
            .expect("send to the bot");
    }

    pub async fn hello(&mut self, heartbeat_interval: u64) {
        self.send(
            json!({ "op": 10, "s": null, "d": { "heartbeat_interval": heartbeat_interval } }),
        )
        .await;
    }

    pub async fn dispatch(&mut self, seq: i64, event: &str, data: Value) {
        self.send(json!({ "op": 0, "s": seq, "t": event, "d": data }))
            .await;
    }

    /// READY with sequence number 1.
    pub async fn ready(&mut self, session_id: &str, resume_url: &str) {
        let data = json!({
            "user": { "username": "docbot" },
            "session_id": session_id,
            "resume_gateway_url": resume_url,
        });
        self.dispatch(1, "READY", data).await;
    }

    pub async fn close(&mut self, code: u16) {
        let frame = CloseFrame {
            code: code.into(),
            reason: "test".into(),
        };
        self.ws
            .send(Message::Close(Some(frame)))
            .await
            .expect("close");
    }

    /// The bot's next payload, heartbeats included.
    pub async fn receive(&mut self) -> Value {
        match self.next_message().await {
            Some(Message::Text(text)) => serde_json::from_str(&text).expect("JSON from the bot"),
            other => panic!("expected a payload, got {other:?}"),
        }
    }

    /// The bot's next payload that is not a heartbeat.
    pub async fn receive_command(&mut self) -> Value {
        loop {
            let payload = self.receive().await;
            if payload["op"] != 1 {
                return payload;
            }
        }
    }

    /// Reads until the bot ends the connection; the close code it gave, if any.
    pub async fn closed_by_bot(&mut self) -> Option<u16> {
        let close = async {
            loop {
                match self.next_message().await {
                    Some(Message::Close(frame)) => return frame.map(|f| f.code.into()),
                    Some(_) => {}
                    None => return None,
                }
            }
        };
        tokio::time::timeout(PATIENCE, close)
            .await
            .expect("the bot should close the connection")
    }

    /// Asserts that the bot sends nothing and keeps the connection for `window`.
    pub async fn stays_quiet(&mut self, window: Duration) {
        if let Ok(message) = tokio::time::timeout(window, self.ws.next()).await {
            panic!("expected silence, got {message:?}");
        }
    }

    async fn next_message(&mut self) -> Option<Message> {
        let next = tokio::time::timeout(PATIENCE, self.ws.next())
            .await
            .expect("the bot should send something");
        next.and_then(Result::ok)
    }
}
