//! Server Telegram Bot API tiruan untuk test: mencatat semua panggilan, membalas seperti Telegram,
//! dan membagikan update lewat `getUpdates`. Hanya memakai pustaka standar.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub const TOKEN: &str = "123456:RAHASIA-token-uji";

/// One Bot API call.
#[derive(Debug, Clone)]
pub struct Call {
    pub method: String,
    /// JSON parameters; for uploads the text parts, plus `file_name`.
    pub params: Value,
    /// The uploaded file.
    pub file: Vec<u8>,
}

impl Call {
    pub fn text(&self) -> &str {
        self.params["text"].as_str().unwrap_or_default()
    }

    /// `callback_data` of every button, in order.
    pub fn buttons(&self) -> Vec<&str> {
        self.params["reply_markup"]["inline_keyboard"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|row| row.as_array().into_iter().flatten())
            .filter_map(|button| button["callback_data"].as_str())
            .collect()
    }
}

#[derive(Default)]
struct State {
    calls: Mutex<Vec<Call>>,
    updates: Mutex<Vec<Value>>,
    /// One-time answers by method.
    overrides: Mutex<Vec<(String, Value)>>,
    /// Bytes every file download returns; empty = a photo.
    download: Mutex<Vec<u8>>,
    next_id: AtomicI64,
    stopped: AtomicBool,
}

pub struct FakeTelegram {
    addr: SocketAddr,
    state: Arc<State>,
}

impl FakeTelegram {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake Telegram");
        let addr = listener.local_addr().expect("fake Telegram address");
        let state = Arc::new(State::default());
        let shared = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if shared.stopped.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(stream) = stream else { continue };
                let shared = Arc::clone(&shared);
                std::thread::spawn(move || {
                    let _ = answer(stream, &shared);
                });
            }
        });
        Self { addr, state }
    }

    pub fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Answer the next call of `method` with this body.
    pub fn reply_next(&self, method: &str, body: Value) {
        let mut overrides = self.state.overrides.lock().unwrap();
        overrides.push((method.into(), body));
    }

    /// Fail the next call of `method`.
    pub fn fail_next(&self, method: &str, code: i64, description: &str) {
        self.reply_next(
            method,
            json!({ "ok": false, "error_code": code, "description": description }),
        );
    }

    pub fn serve_file(&self, bytes: &[u8]) {
        *self.state.download.lock().unwrap() = bytes.to_vec();
    }

    /// Hand out this update; its `update_id` is filled in.
    pub fn push(&self, mut update: Value) {
        let mut updates = self.state.updates.lock().unwrap();
        update["update_id"] = json!(1000 + updates.len());
        updates.push(update);
    }

    pub fn calls(&self) -> Vec<Call> {
        self.state.calls.lock().unwrap().clone()
    }

    /// All calls except polling and "typing…", and forgets them.
    pub fn take(&self) -> Vec<Call> {
        let mut calls = std::mem::take(&mut *self.state.calls.lock().unwrap());
        calls.retain(|call| !["getUpdates", "sendChatAction"].contains(&call.method.as_str()));
        calls
    }

    /// Waits until `done` holds for the calls so far.
    pub async fn wait_for(&self, what: &str, done: impl Fn(&[Call]) -> bool) {
        let started = Instant::now();
        while !done(&self.calls()) {
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "{what}: {:#?}",
                self.calls().iter().map(|c| &c.method).collect::<Vec<_>>()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

impl Drop for FakeTelegram {
    fn drop(&mut self) {
        self.state.stopped.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
    }
}

fn answer(stream: TcpStream, state: &State) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let path = line
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_string();
    let (mut content_type, mut length) = (String::new(), 0usize);
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let Some((name, value)) = header.trim_end().split_once(':') else {
            break;
        };
        match name.to_ascii_lowercase().as_str() {
            "content-type" => content_type = value.trim().to_string(),
            "content-length" => length = value.trim().parse().unwrap_or(0),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;

    let (status, bytes) = if path.starts_with(&format!("/file/bot{TOKEN}/")) {
        let custom = state.download.lock().unwrap().clone();
        let photo = || app::services::image_proc::make_placeholder_jpeg(320, 200).expect("photo");
        (200, if custom.is_empty() { photo() } else { custom })
    } else if let Some(method) = path.strip_prefix(&format!("/bot{TOKEN}/")) {
        let call = read_call(method, &content_type, &body);
        let overridden = {
            let mut overrides = state.overrides.lock().unwrap();
            let at = overrides.iter().position(|(name, _)| name == method);
            at.map(|at| overrides.remove(at).1)
        };
        state.calls.lock().unwrap().push(call.clone());
        let reply = overridden
            .unwrap_or_else(|| json!({ "ok": true, "result": default_result(&call, state) }));
        let status = reply["error_code"].as_i64().unwrap_or(200);
        (status, reply.to_string().into_bytes())
    } else {
        let reply = json!({ "ok": false, "error_code": 401, "description": "Unauthorized" });
        (401, reply.to_string().into_bytes())
    };
    let mut stream = reader.into_inner();
    write!(
        stream,
        "HTTP/1.1 {status} Fake\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        bytes.len()
    )?;
    stream.write_all(&bytes)?;
    stream.flush()
}

fn default_result(call: &Call, state: &State) -> Value {
    match call.method.as_str() {
        "getMe" => json!({ "id": 123456, "is_bot": true, "username": "docbot_uji_bot" }),
        "getUpdates" => {
            let from = call.params["offset"].as_i64().unwrap_or(0);
            let started = Instant::now();
            loop {
                let updates = state.updates.lock().unwrap().clone();
                let new: Vec<Value> = updates
                    .into_iter()
                    .filter(|u| u["update_id"].as_i64() >= Some(from))
                    .collect();
                if !new.is_empty() || started.elapsed() > Duration::from_millis(100) {
                    return json!(new);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        "getFile" => json!({ "file_path": "photos/file_1.jpg" }),
        "sendDocument" => json!({
            "message_id": 500 + state.next_id.fetch_add(1, Ordering::SeqCst),
            "document": { "file_id": "DOKUMEN-TERKIRIM" },
        }),
        "sendMessage" => {
            json!({ "message_id": 500 + state.next_id.fetch_add(1, Ordering::SeqCst) })
        }
        _ => json!(true),
    }
}

fn read_call(method: &str, content_type: &str, body: &[u8]) -> Call {
    let mut call = Call {
        method: method.into(),
        params: serde_json::from_slice(body).unwrap_or(json!({})),
        file: Vec::new(),
    };
    let Some(boundary) = content_type.split("boundary=").nth(1) else {
        return call;
    };
    let delimiter = format!("\r\n--{boundary}");
    let mut rest = body;
    while let Some(split) = find(rest, b"\r\n\r\n") {
        let headers = String::from_utf8_lossy(&rest[..split]).into_owned();
        let content = &rest[split + 4..];
        let Some(end) = find(content, delimiter.as_bytes()) else {
            break;
        };
        let quoted = |name: &str| {
            let value = headers.split(&format!("{name}=\"")).nth(1)?;
            value.split('"').next().map(str::to_string)
        };
        if let Some(file_name) = quoted("filename") {
            call.params["file_name"] = json!(file_name);
            call.file = content[..end].to_vec();
        } else if let Some(name) = quoted("; name") {
            call.params[name] = json!(String::from_utf8_lossy(&content[..end]));
        }
        rest = &content[end + delimiter.len()..];
    }
    call
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}
