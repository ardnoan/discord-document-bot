//! Server Discord tiruan untuk test: HTTP/1.1 sederhana di 127.0.0.1 pada port acak, mencatat
//! semua request, dan membalas seperti REST API Discord. Hanya memakai pustaka standar.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

/// Channel of every message the fake "creates" for an interaction.
pub const INTERACTION_CHANNEL: &str = "999888777";

/// One request the bot sent.
#[derive(Debug, Clone)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub authorization: Option<String>,
    pub user_agent: Option<String>,
    content_type: String,
    body: Vec<u8>,
    answer: Vec<u8>,
}

impl Recorded {
    /// What this server answered, e.g. the created message.
    pub fn answer(&self) -> Value {
        serde_json::from_slice(&self.answer).unwrap_or(Value::Null)
    }

    /// The message payload: the JSON body, or the `payload_json` part of an upload.
    pub fn payload(&self) -> Value {
        let body = match self.part("payload_json") {
            Some((_, bytes)) => bytes,
            None => self.body.clone(),
        };
        serde_json::from_slice(&body).unwrap_or(Value::Null)
    }

    /// Name and bytes of the uploaded file, if any.
    pub fn file(&self) -> Option<(String, Vec<u8>)> {
        let (headers, bytes) = self.part("files[0]")?;
        let name = headers.split("filename=\"").nth(1)?.split('"').next()?;
        Some((name.to_string(), bytes))
    }

    /// Headers and content of one multipart part.
    fn part(&self, name: &str) -> Option<(String, Vec<u8>)> {
        let boundary = self.content_type.split("boundary=").nth(1)?;
        let delimiter = format!("\r\n--{boundary}");
        let mut rest = &self.body[..];
        while let Some(split) = find(rest, b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&rest[..split]).into_owned();
            let content = &rest[split + 4..];
            let end = find(content, delimiter.as_bytes())?;
            if headers.contains(&format!("name=\"{name}\"")) {
                return Some((headers, content[..end].to_vec()));
            }
            rest = &content[end + delimiter.len()..];
        }
        None
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// A one-time answer for the next request with this method and path.
struct Override {
    method: String,
    path: String,
    /// `None` closes the connection without answering.
    answer: Option<(u16, String)>,
    /// Send the headers, then keep the connection open without the body.
    stall_body: bool,
}

#[derive(Default)]
struct State {
    requests: Mutex<Vec<Recorded>>,
    overrides: Mutex<Vec<Override>>,
    next_id: AtomicU64,
    stopped: AtomicBool,
}

pub struct FakeDiscord {
    addr: SocketAddr,
    state: Arc<State>,
}

impl FakeDiscord {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake Discord");
        let addr = listener.local_addr().expect("fake Discord address");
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

    /// API base for `DiscordClient::with_api_base`.
    pub fn base(&self) -> String {
        format!("http://{}/api", self.addr)
    }

    /// URL of a photo this server hands out like Discord's CDN.
    pub fn photo_url(&self) -> String {
        format!("http://{}/cdn/1.jpg", self.addr)
    }

    /// Answer the next `method path` (path below the API base) with this status and body.
    pub fn reply_next(&self, method: &str, path: &str, status: u16, body: impl ToString) {
        self.override_next(method, path, Some((status, body.to_string())));
    }

    /// Close the connection of the next `method path` without an answer.
    pub fn hang_up_next(&self, method: &str, path: &str) {
        self.override_next(method, path, None);
    }

    /// Accept the next `method path` with 200, but never send the promised body.
    pub fn stall_body_next(&self, method: &str, path: &str) {
        self.override_next(method, path, Some((200, "{}".into())));
        let mut overrides = self.state.overrides.lock().unwrap();
        overrides.last_mut().expect("just added").stall_body = true;
    }

    fn override_next(&self, method: &str, path: &str, answer: Option<(u16, String)>) {
        self.state.overrides.lock().unwrap().push(Override {
            method: method.into(),
            path: format!("/api{path}"),
            answer,
            stall_body: false,
        });
    }

    /// API requests so far, oldest first, with paths below the API base. Photo downloads are
    /// left out.
    pub fn api_requests(&self) -> Vec<Recorded> {
        let requests = self.state.requests.lock().unwrap();
        requests
            .iter()
            .filter_map(|r| {
                let path = r.path.strip_prefix("/api")?.to_string();
                Some(Recorded { path, ..r.clone() })
            })
            .collect()
    }

    /// Forget the requests so far.
    pub fn clear(&self) {
        self.state.requests.lock().unwrap().clear();
    }
}

impl Drop for FakeDiscord {
    fn drop(&mut self) {
        self.state.stopped.store(true, Ordering::SeqCst);
        // Wake the accept loop so its thread ends and the port is freed.
        let _ = TcpStream::connect(self.addr);
    }
}

fn answer(stream: TcpStream, state: &State) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut words = line.split_whitespace();
    let method = words.next().unwrap_or_default().to_string();
    let path = words.next().unwrap_or_default().to_string();

    let (mut authorization, mut user_agent) = (None, None);
    let (mut content_type, mut length) = (String::new(), 0usize);
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let Some((name, value)) = header.trim_end().split_once(':') else {
            break;
        };
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "authorization" => authorization = Some(value.to_string()),
            "user-agent" => user_agent = Some(value.to_string()),
            "content-type" => content_type = value.to_string(),
            "content-length" => length = value.parse().unwrap_or(0),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;

    let mut request = Recorded {
        method,
        path,
        authorization,
        user_agent,
        content_type,
        body,
        answer: Vec::new(),
    };

    let overridden = {
        let mut overrides = state.overrides.lock().unwrap();
        overrides
            .iter()
            .position(|o| o.method == request.method && o.path == request.path)
            .map(|i| overrides.remove(i))
    };
    let stall_body = overridden.as_ref().is_some_and(|o| o.stall_body);
    let (status, kind, bytes) = match overridden {
        Some(Override { answer: None, .. }) => {
            state.requests.lock().unwrap().push(request);
            return Ok(());
        }
        Some(Override {
            answer: Some((status, body)),
            ..
        }) => (status, "application/json", body.into_bytes()),
        None => default_answer(&request, state),
    };
    request.answer = bytes.clone();
    state.requests.lock().unwrap().push(request);
    let mut stream = reader.into_inner();
    write!(
        stream,
        "HTTP/1.1 {status} Fake\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        bytes.len()
    )?;
    if stall_body {
        stream.flush()?;
        std::thread::sleep(Duration::from_secs(30));
        return Ok(());
    }
    stream.write_all(&bytes)?;
    stream.flush()
}

fn default_answer(request: &Recorded, state: &State) -> (u16, &'static str, Vec<u8>) {
    if request.method == "GET" && request.path == "/cdn/palsu.jpg" {
        return (200, "image/jpeg", b"ini catatan, bukan foto".to_vec());
    }
    if request.method == "GET" && request.path.starts_with("/cdn/") {
        let photo = app::services::image_proc::make_placeholder_jpeg(320, 200).expect("photo");
        return (200, "image/jpeg", photo);
    }
    let segments: Vec<&str> = request
        .path
        .trim_start_matches("/api/")
        .split('/')
        .collect();
    let channel = match (request.method.as_str(), segments.as_slice()) {
        ("POST", ["webhooks", _, _]) | ("PATCH", ["webhooks", _, _, "messages", "@original"]) => {
            INTERACTION_CHANNEL
        }
        ("POST", ["channels", channel, "messages"]) => channel,
        _ => {
            let body = json!({ "message": "404: Not Found", "code": 0 });
            return (404, "application/json", body.to_string().into_bytes());
        }
    };
    // Like Discord: the full message object, with the attachments it now has.
    let id = 1_500_000_000_000_000_000 + 10 * state.next_id.fetch_add(1, Ordering::SeqCst);
    let attachments: Vec<Value> = request
        .file()
        .map(|(filename, bytes)| {
            json!({
                "id": (id + 1).to_string(),
                "filename": filename,
                "size": bytes.len(),
                "url": format!("https://cdn.discordapp.com/attachments/{channel}/{}/{filename}?ex=1", id + 1),
            })
        })
        .into_iter()
        .collect();
    let message = json!({
        "id": id.to_string(),
        "channel_id": channel,
        "author": { "id": "1583642823926882326", "username": "docbot", "bot": true },
        "content": request.payload()["content"],
        "attachments": attachments,
    });
    (200, "application/json", message.to_string().into_bytes())
}
