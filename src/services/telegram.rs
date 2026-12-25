//! Klien Telegram Bot API.
//!
//! Alamat API Telegram memuat token bot, jadi URL tidak boleh muncul di error, log, atau browser:
//! setiap error dari `reqwest` dibuang URL-nya sebelum disimpan.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use laravel::Result;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::domain::lang::pick;
use crate::domain::platform::Platform;
use crate::services::doc_service::{PhotoSource, SessionPhotoRow};
use crate::services::flow::{OutgoingFile, Person, SendFailure};
use crate::services::photo_file;
use crate::services::stored_file::StoredFile;
use crate::services::ui::{ButtonRows, SelectDef};

const TELEGRAM_API_BASE: &str = "https://api.telegram.org";

/// Bots can't download larger files.
pub const MAX_DOWNLOAD_BYTES: usize = photo_file::MAX_FILE_BYTES as usize;

/// Limit for calls that don't wait for anything on Telegram's side.
const CALL_TIMEOUT: Duration = Duration::from_secs(20);
/// How much later than asked Telegram's answer to a wait for updates may come. A connection that
/// died unnoticed holds up every new message until then, so this is short.
const UPDATES_MARGIN: Duration = Duration::from_secs(5);
/// The largest file a bot may send.
const MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024;
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a look at the start of a file may take.
const LOOK_TIMEOUT: Duration = Duration::from_secs(3);
/// Longest wait Telegram may ask for (429) before a call is given up.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);

/// Telegram's limits are 4096 and 1024 characters after formatting.
const MAX_TEXT_CHARS: usize = 3500;
const MAX_CAPTION_CHARS: usize = 900;
pub const MAX_CALLBACK_BYTES: usize = 64;
/// Longest text in a popup.
pub const MAX_POPUP_CHARS: usize = 200;

/// The commands behind Telegram's menu button, in the current language.
fn command_menu() -> Value {
    json!([
        { "command": "start", "description": pick("Choose a document and start a new draft", "Pilih dokumen dan mulai draft baru") },
        { "command": "status", "description": pick("See what is in the draft", "Lihat isi draft") },
        { "command": "create_doc", "description": pick("Create the document from the draft", "Buat dokumen dari draft") },
        { "command": "skip", "description": pick("Skip an optional field", "Lewati isian opsional") },
        { "command": "cancel", "description": pick("Cancel the draft", "Batalkan draft") },
        { "command": "language", "description": pick("Change the bot's language", "Ganti bahasa bot") },
        { "command": "help", "description": pick("Guide", "Panduan") },
    ])
}

#[derive(Debug, thiserror::Error)]
pub enum TelegramError {
    #[error("{}", pick("Telegram rejected TELEGRAM_BOT_TOKEN", "TELEGRAM_BOT_TOKEN ditolak Telegram"))]
    Unauthorized,
    /// Another program polls with the same token.
    #[error("{}", pick("another program is using the Telegram bot token", "token bot Telegram sedang dipakai program lain"))]
    Conflict,
    #[error("{} ({code}): {description}", pick("Telegram refused the request", "Telegram menolak permintaan"))]
    Api { code: i64, description: String },
    #[error("{what}: {0}", what = pick("Telegram can't be reached", "Telegram tidak bisa dihubungi"))]
    Network(String),
}

impl TelegramError {
    /// The URL holds the bot token, so it never leaves this function.
    fn network(err: reqwest::Error) -> Self {
        Self::Network(err.without_url().to_string())
    }
}

impl From<TelegramError> for SendFailure {
    fn from(err: TelegramError) -> Self {
        match err {
            TelegramError::Api { code: 413, .. } => Self::TooLarge(Platform::Telegram),
            err => Self::Other(err.into()),
        }
    }
}

type Answer<T> = std::result::Result<T, TelegramError>;

#[derive(Debug, Clone, Deserialize)]
pub struct User {
    pub id: i64,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default)]
    pub first_name: String,
    pub last_name: Option<String>,
    pub username: Option<String>,
}

impl User {
    /// This user for the platform-neutral flow.
    pub fn person(&self) -> Person {
        let mut name = self.first_name.trim().to_string();
        if let Some(last) = self.last_name.as_deref().map(str::trim) {
            name = format!("{name} {last}").trim().to_string();
        }
        let username = self.username.clone().unwrap_or_default();
        if name.is_empty() {
            name = if username.is_empty() {
                self.id.to_string()
            } else {
                username.clone()
            };
        }
        Person {
            key: Platform::Telegram.key(&self.id.to_string()),
            username,
            full_name: name.clone(),
            display_name: name,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Chat {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: String,
}

impl Chat {
    pub fn is_private(&self) -> bool {
        self.kind == "private"
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct PhotoSize {
    pub file_id: String,
    #[serde(default)]
    pub width: u64,
    #[serde(default)]
    pub height: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Document {
    pub file_id: String,
    pub file_name: Option<String>,
    pub mime_type: Option<String>,
    pub file_size: Option<u64>,
    /// Telegram makes one for images it can read.
    pub thumbnail: Option<PhotoSize>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Message {
    pub message_id: i64,
    pub from: Option<User>,
    pub chat: Chat,
    pub text: Option<String>,
    pub caption: Option<String>,
    /// Shared by the messages of one album.
    pub media_group_id: Option<String>,
    /// The same photo in several sizes.
    #[serde(default)]
    pub photo: Vec<PhotoSize>,
    pub document: Option<Document>,
}

/// The message a pressed button sits on. Telegram leaves out the rest for old messages.
#[derive(Debug, Clone, Deserialize)]
pub struct CallbackMessage {
    pub message_id: i64,
    pub chat: Chat,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CallbackQuery {
    pub id: String,
    pub from: User,
    pub message: Option<CallbackMessage>,
    pub data: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Update {
    pub update_id: i64,
    pub message: Option<Message>,
    pub callback_query: Option<CallbackQuery>,
}

/// Where a sent document is, for downloading it again.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SentDocument {
    pub file_id: String,
}

impl SentDocument {
    pub fn from_file_ref(file_ref: &str) -> Option<Self> {
        serde_json::from_str(file_ref).ok()
    }
}

/// No `Debug`: it would print the token.
#[derive(Clone)]
pub struct TelegramClient {
    http: reqwest::Client,
    base: String,
    token: String,
    /// See [`Self::swap_newest_prompt`].
    prompts: Arc<Mutex<HashMap<i64, i64>>>,
}

impl TelegramClient {
    pub fn new(token: &str) -> Self {
        Self::with_api_base(token, TELEGRAM_API_BASE)
    }

    /// Talk to another server. For tests: no setting reaches this.
    #[doc(hidden)]
    pub fn with_api_base(token: &str, base: &str) -> Self {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        Self {
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_default(),
            base: base.into(),
            token: token.trim().into(),
            prompts: Arc::default(),
        }
    }

    /// Remembers the newest message with buttons in a chat (`None`: there is none now), and
    /// returns the one before. Lost at a restart; old buttons then go when they are pressed.
    pub fn swap_newest_prompt(&self, chat_id: i64, newest: Option<i64>) -> Option<i64> {
        let mut prompts = self.prompts.lock().unwrap_or_else(|p| p.into_inner());
        match newest {
            Some(message_id) => prompts.insert(chat_id, message_id),
            None => prompts.remove(&chat_id),
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.token.is_empty()
    }

    async fn call(&self, method: &str, params: &Value) -> Answer<Value> {
        self.call_within(method, params, CALL_TIMEOUT).await
    }

    async fn call_within(&self, method: &str, params: &Value, limit: Duration) -> Answer<Value> {
        self.send(method, limit, |request| request.json(params))
            .await
    }

    /// Calls `method`, once more when Telegram asks to wait a moment (429).
    async fn send(
        &self,
        method: &str,
        limit: Duration,
        body: impl Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
    ) -> Answer<Value> {
        let url = format!("{}/bot{}/{method}", self.base, self.token);
        let mut may_retry = true;
        loop {
            let answer: Value = body(self.http.post(&url).timeout(limit))
                .send()
                .await
                .map_err(TelegramError::network)?
                .json()
                .await
                .map_err(TelegramError::network)?;
            if answer["ok"].as_bool() == Some(true) {
                return Ok(answer["result"].clone());
            }
            let code = answer["error_code"].as_i64().unwrap_or(0);
            let wait = answer["parameters"]["retry_after"]
                .as_u64()
                .map(Duration::from_secs)
                .filter(|wait| *wait <= MAX_RETRY_AFTER);
            match (code, wait) {
                (429, Some(wait)) if may_retry => {
                    may_retry = false;
                    tokio::time::sleep(wait).await;
                }
                (401 | 404, _) if method == "getMe" => return Err(TelegramError::Unauthorized),
                (401, _) => return Err(TelegramError::Unauthorized),
                (409, _) => return Err(TelegramError::Conflict),
                _ => {
                    let description = answer["description"].as_str().unwrap_or(pick("no explanation", "tanpa keterangan"));
                    return Err(TelegramError::Api {
                        code,
                        description: description.into(),
                    });
                }
            }
        }
    }

    /// Checks the token and prepares long polling. Returns the bot's username.
    pub async fn prepare(&self) -> Answer<String> {
        let me = self.call("getMe", &json!({})).await?;
        // A webhook left from elsewhere would block polling.
        self.call("deleteWebhook", &json!({})).await?;
        self.call("setMyCommands", &json!({ "commands": command_menu() }))
            .await?;
        Ok(me["username"].as_str().unwrap_or("bot").into())
    }

    /// Shows one chat's command menu in the current language.
    pub async fn set_chat_commands(&self, chat_id: i64) -> Answer<()> {
        let params = json!({
            "commands": command_menu(),
            "scope": { "type": "chat", "chat_id": chat_id },
        });
        self.call("setMyCommands", &params).await?;
        Ok(())
    }

    /// Waits up to `wait` for updates from `offset` on; asking confirms all earlier ones.
    /// Returns the raw updates, so one that can't be read doesn't hide the others.
    pub async fn updates(&self, offset: Option<i64>, wait: Duration) -> Answer<Vec<Value>> {
        let params = json!({
            "offset": offset,
            "timeout": wait.as_secs(),
            "allowed_updates": ["message", "callback_query"],
        });
        let updates = self
            .call_within("getUpdates", &params, wait + UPDATES_MARGIN)
            .await?;
        Ok(updates.as_array().cloned().unwrap_or_default())
    }

    /// Returns the new message's id.
    pub async fn send_message(&self, chat_id: i64, text: &str, rows: &ButtonRows) -> Answer<i64> {
        let message = self
            .call(
                "sendMessage",
                &message_params(chat_id, text, &keyboard(rows)),
            )
            .await?;
        Ok(message["message_id"].as_i64().unwrap_or(0))
    }

    /// Shows "typing…" in the chat until the next message, at most 5 seconds.
    pub async fn show_typing(&self, chat_id: i64) -> Answer<()> {
        let params = json!({ "chat_id": chat_id, "action": "typing" });
        self.call("sendChatAction", &params).await?;
        Ok(())
    }

    /// Takes the buttons off one of the bot's messages; its text stays.
    pub async fn remove_buttons(&self, chat_id: i64, message_id: i64) -> Answer<()> {
        let params = json!({ "chat_id": chat_id, "message_id": message_id });
        self.call("editMessageReplyMarkup", &params).await?;
        Ok(())
    }

    /// A menu becomes one button per choice. Returns the new message's id.
    pub async fn send_select(&self, chat_id: i64, text: &str, select: &SelectDef) -> Answer<i64> {
        let rows: Vec<Value> = select
            .options
            .iter()
            .filter(|(_, value)| value.len() <= MAX_CALLBACK_BYTES)
            .map(|(label, value)| json!([{ "text": label, "callback_data": value }]))
            .collect();
        let params = message_params(chat_id, text, &json!({ "inline_keyboard": rows }));
        let message = self.call("sendMessage", &params).await?;
        Ok(message["message_id"].as_i64().unwrap_or(0))
    }

    /// Replaces a message of the bot, buttons included.
    pub async fn edit_message(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &str,
        rows: &ButtonRows,
    ) -> Answer<()> {
        let mut params = message_params(chat_id, text, &keyboard(rows));
        params["message_id"] = json!(message_id);
        match self.call("editMessageText", &params).await {
            // The message already says exactly this.
            Err(TelegramError::Api { description, .. }) if description.contains("not modified") => {
                Ok(())
            }
            other => other.map(|_| ()),
        }
    }

    /// Ends the waiting state of a pressed button, with `popup` as a dialog if there is one.
    pub async fn answer_callback(&self, id: &str, popup: Option<&str>) -> Answer<()> {
        let params = match popup {
            Some(text) => json!({ "callback_query_id": id, "text": text, "show_alert": true }),
            None => json!({ "callback_query_id": id }),
        };
        self.call("answerCallbackQuery", &params).await?;
        Ok(())
    }

    /// Sends a finished document. `None` when it arrived but Telegram did not say where it is.
    pub async fn send_document(
        &self,
        chat_id: i64,
        file: OutgoingFile,
    ) -> std::result::Result<Option<StoredFile>, SendFailure> {
        if file.bytes.len() > MAX_UPLOAD_BYTES {
            return Err(SendFailure::TooLarge(Platform::Telegram));
        }
        let caption = to_html(&shorten(&file.caption, MAX_CAPTION_CHARS));
        // Shared, not copied, when the upload has to be sent again.
        let bytes = bytes::Bytes::from(file.bytes);
        let size = bytes.len();
        let mut headers = HeaderMap::new();
        if let Ok(mime) = HeaderValue::from_str(&file.mime_type) {
            headers.insert(CONTENT_TYPE, mime);
        }
        let message = self
            .send("sendDocument", UPLOAD_TIMEOUT, |request| {
                let part = Part::stream_with_length(bytes.clone(), size as u64)
                    .file_name(file.filename.clone())
                    .headers(headers.clone());
                request.multipart(
                    Form::new()
                        .text("chat_id", chat_id.to_string())
                        .text("caption", caption.clone())
                        .text("parse_mode", "HTML")
                        .part("document", part),
                )
            })
            .await?;
        let file_id = message["document"]["file_id"].as_str();
        if file_id.is_none() {
            tracing::warn!("Telegram accepted a file but its answer has no readable file location");
        }
        Ok(file_id.map(|file_id| StoredFile {
            platform: Platform::Telegram.as_str().into(),
            file_ref: json!({
                "chat_id": chat_id,
                "message_id": message["message_id"],
                "file_id": file_id,
            }),
            filename: file.filename.clone(),
            size: size as i64,
        }))
    }

    /// Whether a file users sent really is an image. One that can't be looked at in time counts as
    /// one: Create Doc still names the photo that turns out to be broken.
    pub async fn is_image(&self, file_id: &str) -> bool {
        let look = async {
            let file = self.call("getFile", &json!({ "file_id": file_id })).await.ok()?;
            let url = format!("{}/file/bot{}/{}", self.base, self.token, file["file_path"].as_str()?);
            let answer = photo_file::head_only(self.http.get(&url)).send().await.ok()?;
            photo_file::answer_is_image(answer).await
        };
        let seen = tokio::time::timeout(LOOK_TIMEOUT, look).await;
        seen.ok().flatten().unwrap_or(true)
    }

    /// Downloads a file users or the bot sent, at most [`MAX_DOWNLOAD_BYTES`].
    pub async fn download(&self, file_id: &str) -> Answer<Vec<u8>> {
        let too_big = || TelegramError::Api {
            code: 413,
            description: pick("the file is larger than 20 MB", "file lebih besar dari 20 MB").into(),
        };
        let file = self.call("getFile", &json!({ "file_id": file_id })).await?;
        let path = file["file_path"].as_str().ok_or(TelegramError::Api {
            code: 404,
            description: pick("the file is no longer available", "file sudah tidak tersedia").into(),
        })?;
        let url = format!("{}/file/bot{}/{path}", self.base, self.token);
        let mut answer = self
            .http
            .get(&url)
            .timeout(UPLOAD_TIMEOUT)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(TelegramError::network)?;
        let mut bytes = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(TelegramError::network)? {
            if bytes.len() + chunk.len() > MAX_DOWNLOAD_BYTES {
                return Err(too_big());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
}

/// Photos of a Telegram draft are stored by their file id, in `attachment_url`.
impl PhotoSource for TelegramClient {
    async fn fetch(&self, photo: &SessionPhotoRow) -> Result<Vec<u8>> {
        Ok(self.download(&photo.attachment_url).await?)
    }
}

fn message_params(chat_id: i64, text: &str, keyboard: &Value) -> Value {
    json!({
        "chat_id": chat_id,
        "text": to_html(&shorten(text, MAX_TEXT_CHARS)),
        "parse_mode": "HTML",
        "link_preview_options": { "is_disabled": true },
        "reply_markup": keyboard,
    })
}

fn keyboard(rows: &ButtonRows) -> Value {
    let rows: Vec<Vec<Value>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|button| {
                    // Too long for Telegram only with a long field key; then the button means
                    // "the current field".
                    let data = match button.custom_id.as_str() {
                        id if id.len() <= MAX_CALLBACK_BYTES => id,
                        id if id.starts_with("skip_field:") => "skip_field",
                        _ => "tidak_didukung",
                    };
                    json!({ "text": button.label, "callback_data": data })
                })
                .collect()
        })
        .collect();
    json!({ "inline_keyboard": rows })
}

fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.into();
    }
    let mut short: String = text.chars().take(max).collect();
    short.push('…');
    short
}

/// The core's markup (`**bold**`, `*italic*`, code in backticks) as Telegram HTML. A mark without
/// its partner stays as typed, so the result is always well-formed.
fn to_html(text: &str) -> String {
    let mut html = String::with_capacity(text.len() + 32);
    let mut rest = text;
    while let Some(at) = rest.find(['`', '*']) {
        escape_into(&mut html, &rest[..at]);
        rest = &rest[at..];
        let mark = ["**", "*", "`"]
            .into_iter()
            .find(|mark| rest.starts_with(mark))
            .unwrap_or("*");
        let inner = &rest[mark.len()..];
        let end = inner
            .find(mark)
            .filter(|end| *end > 0 && !inner[..*end].contains("\n\n"))
            // `2 * 3 * 4` is not italic.
            .filter(|end| {
                let inside = &inner[..*end];
                mark != "*" || (inside.trim() == inside && !inside.ends_with('*'))
            });
        let Some(end) = end else {
            escape_into(&mut html, mark);
            rest = inner;
            continue;
        };
        let inside = &inner[..end];
        match mark {
            // Commands stay plain, so Telegram makes them tappable.
            "`" if inside.starts_with('/') => escape_into(&mut html, inside),
            "`" => {
                html.push_str("<code>");
                escape_into(&mut html, inside);
                html.push_str("</code>");
            }
            "**" => {
                html.push_str("<b>");
                html.push_str(&to_html(inside));
                html.push_str("</b>");
            }
            _ => {
                html.push_str("<i>");
                html.push_str(&to_html(inside));
                html.push_str("</i>");
            }
        }
        rest = &inner[end + mark.len()..];
    }
    escape_into(&mut html, rest);
    html
}

/// The text without markup, for popups.
pub fn to_plain(text: &str) -> String {
    text.replace(['*', '`'], "")
}

fn escape_into(html: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => html.push_str("&amp;"),
            '<' => html.push_str("&lt;"),
            '>' => html.push_str("&gt;"),
            c => html.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::ui::ButtonDef;

    #[test]
    fn markup_becomes_well_formed_html() {
        for (text, html) in [
            (
                "**[D2P v2]**\nIsi: **Nama**",
                "<b>[D2P v2]</b>\nIsi: <b>Nama</b>",
            ),
            ("ID `123` dan `/start`", "ID <code>123</code> dan /start"),
            ("*Ketik di sini.*", "<i>Ketik di sini.</i>"),
            ("*(cek `/status`)*", "<i>(cek /status)</i>"),
            // Text from users and admins can't break the message.
            ("a < b & c > d", "a &lt; b &amp; c &gt; d"),
            ("**<b>x</b>**", "<b>&lt;b&gt;x&lt;/b&gt;</b>"),
            ("2 * 3 * 4", "2 * 3 * 4"),
            ("tidak **ditutup", "tidak **ditutup"),
            (
                "`kode **bukan tebal**`",
                "<code>kode **bukan tebal**</code>",
            ),
            ("**", "**"),
            ("", ""),
        ] {
            assert_eq!(to_html(text), html, "{text}");
        }
    }

    #[test]
    fn buttons_fit_telegrams_limits() {
        let long = format!("skip_field:{}", "k".repeat(60));
        let rows = vec![vec![
            ButtonDef::secondary("Lewati", long),
            ButtonDef::success("Coba lagi", "create_doc:42"),
        ]];
        let keyboard = keyboard(&rows);
        let buttons = &keyboard["inline_keyboard"][0];
        assert_eq!(buttons[0]["callback_data"], "skip_field");
        assert_eq!(buttons[1]["callback_data"], "create_doc:42");
        assert_eq!(buttons[1]["text"], "Coba lagi");
    }

    #[tokio::test]
    async fn errors_never_show_the_token() {
        let client = TelegramClient::with_api_base("123:RAHASIA", "http://127.0.0.1:1");
        let error = client.prepare().await.unwrap_err();
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains("RAHASIA"), "{text}");
        }
        assert!(matches!(error, TelegramError::Network(_)));
    }

    #[test]
    fn people_without_a_username_still_have_a_name() {
        let user = |json: Value| serde_json::from_value::<User>(json).unwrap().person();
        let full = user(
            json!({ "id": 7, "first_name": "Budi", "last_name": "Santoso", "username": "budi" }),
        );
        assert_eq!(
            (full.key.as_str(), full.full_name.as_str()),
            ("tg:7", "Budi Santoso")
        );
        assert_eq!(
            user(json!({ "id": 7, "first_name": "Budi" })).display_name,
            "Budi"
        );
        assert_eq!(user(json!({ "id": 7 })).display_name, "7");
    }
}
