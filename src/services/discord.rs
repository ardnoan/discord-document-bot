use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use laravel::{Error as LError, Result};
use reqwest::multipart::{Form, Part};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::services::stored_file::StoredFile;

pub const DISCORD_API_BASE: &str = "https://discord.com/api/v10";

/// `StoredFile::platform` of files sent by this module.
pub const FILE_PLATFORM: &str = "discord";

// Interaction types
pub const INTERACTION_PING: u8 = 1;
pub const INTERACTION_APP_COMMAND: u8 = 2;
pub const INTERACTION_MESSAGE_COMPONENT: u8 = 3;
pub const INTERACTION_MODAL_SUBMIT: u8 = 5;

// Interaction callback types
pub const CALLBACK_PONG: u8 = 1;
pub const CALLBACK_CHANNEL_MESSAGE: u8 = 4;
pub const CALLBACK_DEFERRED_CHANNEL_MESSAGE: u8 = 5;
pub const CALLBACK_UPDATE_MESSAGE: u8 = 7;
pub const CALLBACK_MODAL: u8 = 9;

// Message flags
pub const FLAG_EPHEMERAL: u64 = 1 << 6;

// Button styles
pub const BTN_PRIMARY: u8 = 1;
pub const BTN_SECONDARY: u8 = 2;
pub const BTN_SUCCESS: u8 = 3;
pub const BTN_DANGER: u8 = 4;

// Component types
pub const COMPONENT_ACTION_ROW: u8 = 1;
pub const COMPONENT_STRING_SELECT: u8 = 3;
/// Most options in one string select.
pub const MAX_SELECT_OPTIONS: usize = 25;

fn dc_err(e: impl std::fmt::Display) -> LError {
    LError::msg(e.to_string())
}

/// Verify Discord's mandatory Ed25519 signature for HTTP Interactions endpoints.
pub fn verify_discord_signature(
    public_key_hex: &str,
    signature_hex: &str,
    timestamp: &str,
    body: &[u8],
) -> bool {
    let Ok(pk_vec) = hex::decode(public_key_hex.trim()) else {
        return false;
    };
    let Ok(pk_arr): std::result::Result<[u8; 32], _> = pk_vec.try_into() else {
        return false;
    };
    let Ok(verifying_key) = VerifyingKey::from_bytes(&pk_arr) else {
        return false;
    };

    let Ok(sig_vec) = hex::decode(signature_hex.trim()) else {
        return false;
    };
    let Ok(sig_arr): std::result::Result<[u8; 64], _> = sig_vec.try_into() else {
        return false;
    };
    let sig = Signature::from_bytes(&sig_arr);

    let mut msg = Vec::with_capacity(timestamp.len() + body.len());
    msg.extend_from_slice(timestamp.as_bytes());
    msg.extend_from_slice(body);

    verifying_key.verify(&msg, &sig).is_ok()
}

#[derive(Debug, Clone)]
pub struct DiscordClient {
    http: reqwest::Client,
    api_base: String,
    token: String,
    application_id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DiscordUser {
    pub id: String,
    pub username: String,
    pub global_name: Option<String>,
    #[serde(default)]
    pub bot: bool,
}

impl DiscordUser {
    pub fn display_name(&self) -> String {
        if let Some(g) = &self.global_name {
            if !g.trim().is_empty() {
                return g.clone();
            }
        }
        format!("@{}", self.username)
    }

    pub fn full_name(&self) -> String {
        self.global_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.username.clone())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct DiscordMember {
    pub user: Option<DiscordUser>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DiscordAttachment {
    pub id: String,
    pub filename: String,
    pub url: String,
    pub content_type: Option<String>,
    pub size: Option<u64>,
}

impl DiscordAttachment {
    pub fn is_image(&self) -> bool {
        let by_mime = self
            .content_type
            .as_deref()
            .map(|m| m.starts_with("image/"))
            .unwrap_or(false);
        let lower = self.filename.to_ascii_lowercase();
        let by_ext = lower.ends_with(".jpg")
            || lower.ends_with(".jpeg")
            || lower.ends_with(".png")
            || lower.ends_with(".webp");
        by_mime || by_ext
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct DiscordMessage {
    pub id: String,
    pub channel_id: String,
    pub author: DiscordUser,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub attachments: Vec<DiscordAttachment>,
}

/// Where a file the bot sent is on Discord; serialized as `StoredFile::file_ref`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SentFile {
    pub channel_id: String,
    pub message_id: String,
    pub attachment_id: String,
}

impl SentFile {
    /// Read the location from the message object Discord answers an upload with.
    fn from_message(body: &str) -> Option<Self> {
        let message: Value = serde_json::from_str(body).ok()?;
        let id = |value: &Value| value.as_str().map(str::to_string);
        let sent = Self {
            channel_id: id(&message["channel_id"])?,
            message_id: id(&message["id"])?,
            attachment_id: id(&message["attachments"][0]["id"])?,
        };
        sent.has_valid_ids().then_some(sent)
    }

    /// Read a location back from `StoredFile::file_ref`.
    pub fn from_file_ref(file_ref: &str) -> Option<Self> {
        let sent: Self = serde_json::from_str(file_ref).ok()?;
        sent.has_valid_ids().then_some(sent)
    }

    /// Discord IDs are digits only. Anything else must not end up in an API path.
    fn has_valid_ids(&self) -> bool {
        [&self.channel_id, &self.message_id, &self.attachment_id]
            .iter()
            .all(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    }

    pub fn into_stored(self, filename: &str, size: usize) -> StoredFile {
        StoredFile {
            platform: FILE_PLATFORM.into(),
            file_ref: json!(self),
            filename: filename.into(),
            size: size as i64,
        }
    }
}

/// Why the current URL of a sent file could not be fetched. The text is shown to the admin.
#[derive(Debug, thiserror::Error)]
pub enum FileUrlError {
    #[error("Pesan dokumen ini sudah dihapus di Discord.")]
    Deleted,
    #[error("Bot tidak bisa membaca channel tempat dokumen ini dikirim.")]
    NoAccess,
    /// Anything else; the reason is only for the log.
    #[error("Discord tidak bisa dihubungi. Coba lagi sebentar.")]
    Unavailable(String),
}

impl FileUrlError {
    fn unavailable(reason: impl std::fmt::Display) -> Self {
        Self::Unavailable(reason.to_string())
    }
}

/// `url` when it is an HTTPS link on exactly one of Discord's CDN hosts, the only places an
/// admin download may be redirected to.
fn discord_cdn_url(url: &str) -> Option<String> {
    let url = reqwest::Url::parse(url).ok()?;
    let trusted = url.scheme() == "https"
        && matches!(
            url.host_str(),
            Some("cdn.discordapp.com" | "media.discordapp.net")
        )
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    trusted.then(|| url.into())
}

/// How long to wait for the rest of the answer once Discord has accepted a file.
const SENT_ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
/// How long an admin waits for a download link.
const FILE_URL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The location in Discord's answer to a successful upload. `None` is only logged: the file has
/// already reached the user, so an unreadable or slow answer is not a failure.
async fn read_sent_file(resp: reqwest::Response) -> Option<SentFile> {
    let sent = match tokio::time::timeout(SENT_ANSWER_TIMEOUT, resp.text()).await {
        Ok(Ok(body)) => SentFile::from_message(&body),
        Ok(Err(_)) | Err(_) => None,
    };
    if sent.is_none() {
        tracing::warn!("Discord accepted a file but its answer has no readable file location");
    }
    sent
}

#[derive(Debug, Clone, Deserialize)]
pub struct DiscordInteraction {
    pub id: String,
    pub application_id: String,
    #[serde(rename = "type")]
    pub kind: u8,
    pub token: String,
    pub channel_id: Option<String>,
    pub guild_id: Option<String>,
    pub member: Option<DiscordMember>,
    pub user: Option<DiscordUser>,
    pub data: Option<Value>,
    /// The message a component sits on (component interactions only).
    #[serde(default)]
    pub message: Option<Value>,
}

impl DiscordInteraction {
    pub fn actor(&self) -> Option<&DiscordUser> {
        self.user
            .as_ref()
            .or_else(|| self.member.as_ref().and_then(|m| m.user.as_ref()))
    }

    /// Whether the component that was used sits on an ephemeral message.
    pub fn from_ephemeral_message(&self) -> bool {
        self.message
            .as_ref()
            .and_then(|m| m["flags"].as_u64())
            .is_some_and(|flags| flags & FLAG_EPHEMERAL != 0)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ButtonDef {
    pub label: String,
    pub custom_id: String,
    pub style: u8,
}

impl ButtonDef {
    pub fn primary(label: impl Into<String>, custom_id: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            custom_id: custom_id.into(),
            style: BTN_PRIMARY,
        }
    }

    pub fn secondary(label: impl Into<String>, custom_id: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            custom_id: custom_id.into(),
            style: BTN_SECONDARY,
        }
    }

    pub fn success(label: impl Into<String>, custom_id: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            custom_id: custom_id.into(),
            style: BTN_SUCCESS,
        }
    }

    pub fn danger(label: impl Into<String>, custom_id: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            custom_id: custom_id.into(),
            style: BTN_DANGER,
        }
    }
}

/// Convert rows of buttons (max 5 rows, max 5 buttons/row) into Discord ActionRow components JSON.
pub fn build_components(rows: &[Vec<ButtonDef>]) -> Value {
    let json_rows: Vec<Value> = rows
        .iter()
        .filter(|r| !r.is_empty())
        .take(5)
        .map(|row| {
            let btns: Vec<Value> = row
                .iter()
                .take(5)
                .map(|b| {
                    json!({
                        "type": 2,
                        "style": b.style,
                        "label": truncate_str(&b.label, 80),
                        "custom_id": truncate_str(&b.custom_id, 100),
                    })
                })
                .collect();
            json!({
                "type": 1,
                "components": btns,
            })
        })
        .collect();
    Value::Array(json_rows)
}

pub fn msg_response(content: &str, rows: &[Vec<ButtonDef>], ephemeral: bool) -> Value {
    let mut data = json!({
        "content": truncate_str(content, 1950),
    });
    if !rows.is_empty() {
        data["components"] = build_components(rows);
    }
    if ephemeral {
        data["flags"] = json!(FLAG_EPHEMERAL);
    }
    json!({
        "type": CALLBACK_CHANNEL_MESSAGE,
        "data": data,
    })
}

/// Edit the message the component sits on: its content and components are replaced
/// (an empty `rows` removes them).
pub fn update_message_response(content: &str, rows: &[Vec<ButtonDef>]) -> Value {
    json!({
        "type": CALLBACK_UPDATE_MESSAGE,
        "data": {
            "content": truncate_str(content, 1950),
            "components": build_components(rows),
        },
    })
}

/// One string select menu: `options` are `(label, value)` pairs.
#[derive(Debug, Clone)]
pub struct SelectDef {
    pub custom_id: String,
    pub placeholder: String,
    pub options: Vec<(String, String)>,
}

/// A string select in its own action row, within Discord's limits (25 options, 100-char
/// label/value/custom_id, 150-char placeholder).
pub fn build_select_components(select: &SelectDef) -> Value {
    let options: Vec<Value> = select
        .options
        .iter()
        .take(MAX_SELECT_OPTIONS)
        .map(|(label, value)| {
            json!({
                "label": truncate_str(label, 100),
                "value": truncate_str(value, 100),
            })
        })
        .collect();
    json!([{
        "type": COMPONENT_ACTION_ROW,
        "components": [{
            "type": COMPONENT_STRING_SELECT,
            "custom_id": truncate_str(&select.custom_id, 100),
            "placeholder": truncate_str(&select.placeholder, 150),
            "options": options,
        }],
    }])
}

pub fn msg_response_select(content: &str, select: &SelectDef, ephemeral: bool) -> Value {
    let mut resp = msg_response(content, &[], ephemeral);
    resp["data"]["components"] = build_select_components(select);
    resp
}

/// Mentions a public message may ping: none, since its caption carries text users typed.
fn no_mentions() -> Value {
    json!({ "parse": [] })
}

/// `payload_json` of a followup carrying a file: no `flags`, so everyone in the channel sees it.
pub fn followup_file_payload(content: &str) -> Value {
    json!({ "content": truncate_str(content, 1950), "allowed_mentions": no_mentions() })
}

pub fn deferred_response(ephemeral: bool) -> Value {
    let mut data = json!({});
    if ephemeral {
        data["flags"] = json!(FLAG_EPHEMERAL);
    }
    json!({
        "type": CALLBACK_DEFERRED_CHANNEL_MESSAGE,
        "data": data,
    })
}

pub fn modal_response(
    custom_id: &str,
    title: &str,
    input_id: &str,
    label: &str,
    placeholder: Option<&str>,
    required: bool,
) -> Value {
    let mut input = json!({
        "type": 4, // TextInput
        "custom_id": truncate_str(input_id, 100),
        "style": 2, // Paragraph (supports short or multiline values nicely)
        "label": truncate_str(label, 45),
        "required": required,
    });
    if let Some(ph) = placeholder {
        if !ph.trim().is_empty() {
            input["placeholder"] = json!(truncate_str(ph, 100));
        }
    }
    json!({
        "type": CALLBACK_MODAL,
        "data": {
            "custom_id": truncate_str(custom_id, 100),
            "title": truncate_str(title, 45),
            "components": [{
                "type": 1,
                "components": [input],
            }],
        },
    })
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars.saturating_sub(1)).collect::<String>() + "…"
    }
}

/// Build the full list of Discord slash commands (zero-hardcode for doc types!).
pub fn slash_commands_definition() -> Value {
    json!([
        {
            "name": "start",
            "description": "Mulai draft dokumen baru dan pilih jenis dokumen",
            "integration_types": [0, 1],
            "contexts": [0, 1, 2]
        },
        {
            "name": "upload",
            "description": "Unggah 1-5 foto evidence sekaligus ke draft aktif",
            "integration_types": [0, 1],
            "contexts": [0, 1, 2],
            "options": [
                { "type": 11, "name": "foto1", "description": "Foto evidence #1", "required": true },
                { "type": 11, "name": "foto2", "description": "Foto evidence #2", "required": false },
                { "type": 11, "name": "foto3", "description": "Foto evidence #3", "required": false },
                { "type": 11, "name": "foto4", "description": "Foto evidence #4", "required": false },
                { "type": 11, "name": "foto5", "description": "Foto evidence #5", "required": false },
                { "type": 3, "name": "caption", "description": "Caption opsional untuk foto yang diunggah", "required": false }
            ]
        },
        {
            "name": "status",
            "description": "Lihat progress draft dokumen aktif dan jumlah foto",
            "integration_types": [0, 1],
            "contexts": [0, 1, 2]
        },
        {
            "name": "create_doc",
            "description": "Proses semua foto dan buat dokumen selesai (PDF/DOCX)",
            "integration_types": [0, 1],
            "contexts": [0, 1, 2]
        },
        {
            "name": "cancel",
            "description": "Batalkan draft dokumen yang sedang aktif",
            "integration_types": [0, 1],
            "contexts": [0, 1, 2]
        },
        {
            "name": "help",
            "description": "Tampilkan panduan penggunaan bot",
            "integration_types": [0, 1],
            "contexts": [0, 1, 2]
        },
        {
            "name": "admin_users",
            "description": "[Admin] Lihat daftar whitelist user Discord",
            "integration_types": [0, 1],
            "contexts": [0, 1, 2]
        },
        {
            "name": "admin_allow",
            "description": "[Admin] Izinkan user Discord memakai bot",
            "integration_types": [0, 1],
            "contexts": [0, 1, 2],
            "options": [
                { "type": 3, "name": "user_id", "description": "Discord User ID (snowflake)", "required": true },
                {
                    "type": 3,
                    "name": "role",
                    "description": "Role user (default: user)",
                    "required": false,
                    "choices": [
                        { "name": "user", "value": "user" },
                        { "name": "admin", "value": "admin" }
                    ]
                }
            ]
        },
        {
            "name": "admin_revoke",
            "description": "[Admin] Cabut akses user Discord dari whitelist",
            "integration_types": [0, 1],
            "contexts": [0, 1, 2],
            "options": [
                { "type": 3, "name": "user_id", "description": "Discord User ID (snowflake)", "required": true }
            ]
        },
        {
            "name": "admin_docs",
            "description": "[Admin] Lihat daftar tipe dokumen terdaftar",
            "integration_types": [0, 1],
            "contexts": [0, 1, 2]
        },
        {
            "name": "admin_upload_template",
            "description": "[Admin] Upload template .typ (PDF) atau .docx (Word) baru",
            "integration_types": [0, 1],
            "contexts": [0, 1, 2],
            "options": [
                { "type": 3, "name": "slug", "description": "Slug tipe dokumen (misal: d2p)", "required": true },
                { "type": 11, "name": "file", "description": "File template .typ atau .docx", "required": true }
            ]
        },
        {
            "name": "admin_upload_schema",
            "description": "[Admin] Upload schema YAML/JSON untuk membuat atau update tipe dokumen",
            "integration_types": [0, 1],
            "contexts": [0, 1, 2],
            "options": [
                { "type": 11, "name": "file", "description": "File schema .yaml atau .json", "required": true }
            ]
        }
    ])
}

/// Answer of `GET /gateway/bot`.
#[derive(Debug)]
pub struct GatewayInfo {
    pub url: String,
    pub session_start_limit: Option<SessionStartLimit>,
}

/// How many Gateway sessions the bot may still start.
#[derive(Debug)]
pub struct SessionStartLimit {
    pub remaining: u64,
    /// Milliseconds until the limit resets.
    pub reset_after: u64,
}

#[derive(Debug)]
pub enum GatewayInfoError {
    /// Discord rejects the bot token.
    Unauthorized,
    Unavailable(String),
}

impl DiscordClient {
    pub fn new(token: String, application_id: String) -> Self {
        Self::with_api_base(token, application_id, DISCORD_API_BASE.into())
    }

    /// A client that talks to another server than Discord. For tests only: production uses
    /// [`Self::new`], and no setting can change the address the bot token is sent to.
    #[doc(hidden)]
    pub fn with_api_base(token: String, application_id: String, api_base: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .expect("build reqwest client");
        Self {
            http,
            api_base,
            token,
            application_id,
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.token.trim().is_empty()
    }

    fn api_url(&self, path: impl std::fmt::Display) -> String {
        format!("{}{path}", self.api_base)
    }

    fn auth_header(&self) -> String {
        format!("Bot {}", self.token.trim())
    }

    /// Respond directly to a Gateway `INTERACTION_CREATE` event via REST callback.
    pub async fn create_interaction_callback(
        &self,
        interaction_id: &str,
        interaction_token: &str,
        payload: Value,
    ) -> Result<()> {
        let url = self.api_url(format_args!(
            "/interactions/{interaction_id}/{interaction_token}/callback"
        ));
        let resp = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| dc_err(format!("Discord interaction callback failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(dc_err(format!(
                "Discord callback error ({status}): {body}"
            )));
        }
        Ok(())
    }

    /// Edit the original deferred interaction reply (text + optional buttons).
    pub async fn edit_interaction_response(
        &self,
        app_id: &str,
        interaction_token: &str,
        content: &str,
        rows: &[Vec<ButtonDef>],
    ) -> Result<Value> {
        let url = self.api_url(format_args!(
            "/webhooks/{app_id}/{interaction_token}/messages/@original"
        ));
        let mut payload = json!({ "content": truncate_str(content, 1950) });
        payload["components"] = if rows.is_empty() {
            json!([])
        } else {
            build_components(rows)
        };
        let resp = self
            .http
            .patch(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| dc_err(format!("Discord edit response failed: {e}")))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(dc_err(format!(
                "Discord edit response error ({status}): {text}"
            )));
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// Edit the original deferred interaction reply and attach a generated file (.pdf / .docx).
    pub async fn edit_interaction_with_file(
        &self,
        app_id: &str,
        interaction_token: &str,
        content: &str,
        filename: &str,
        mime_type: &str,
        bytes: Vec<u8>,
    ) -> Result<Option<SentFile>> {
        let url = self.api_url(format_args!(
            "/webhooks/{app_id}/{interaction_token}/messages/@original"
        ));
        let payload = json!({
            "content": truncate_str(content, 1950),
            "components": [],
            "allowed_mentions": no_mentions(),
        });
        let file_part = Part::bytes(bytes)
            .file_name(filename.to_string())
            .mime_str(mime_type)
            .map_err(dc_err)?;
        let form = Form::new()
            .text("payload_json", payload.to_string())
            .part("files[0]", file_part);

        let resp = self
            .http
            .patch(&url)
            .multipart(form)
            .send()
            .await
            .map_err(|e| dc_err(format!("Discord upload doc failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(dc_err(format!(
                "Discord upload doc error ({status}): {body}"
            )));
        }
        Ok(read_sent_file(resp).await)
    }

    /// Post a new, public followup message for the interaction with a generated file attached.
    pub async fn send_followup_with_file(
        &self,
        app_id: &str,
        interaction_token: &str,
        content: &str,
        filename: &str,
        mime_type: &str,
        bytes: Vec<u8>,
    ) -> Result<Option<SentFile>> {
        let url = self.api_url(format_args!("/webhooks/{app_id}/{interaction_token}"));
        let file_part = Part::bytes(bytes)
            .file_name(filename.to_string())
            .mime_str(mime_type)
            .map_err(dc_err)?;
        let form = Form::new()
            .text("payload_json", followup_file_payload(content).to_string())
            .part("files[0]", file_part);

        let resp = self
            .http
            .post(&url)
            .multipart(form)
            .send()
            .await
            .map_err(|e| dc_err(format!("Discord followup doc failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(dc_err(format!(
                "Discord followup doc error ({status}): {body}"
            )));
        }
        Ok(read_sent_file(resp).await)
    }

    /// Send a regular message in a Discord channel/DM (used by Gateway mode).
    pub async fn send_channel_message(
        &self,
        channel_id: &str,
        content: &str,
        rows: &[Vec<ButtonDef>],
    ) -> Result<Value> {
        let mut payload = json!({ "content": truncate_str(content, 1950) });
        if !rows.is_empty() {
            payload["components"] = build_components(rows);
        }
        self.post_channel_message(channel_id, &payload).await
    }

    /// Send a channel/DM message with one string select menu (used by Gateway mode).
    pub async fn send_channel_select(
        &self,
        channel_id: &str,
        content: &str,
        select: &SelectDef,
    ) -> Result<()> {
        let payload = json!({
            "content": truncate_str(content, 1950),
            "components": build_select_components(select),
        });
        self.post_channel_message(channel_id, &payload).await?;
        Ok(())
    }

    async fn post_channel_message(&self, channel_id: &str, payload: &Value) -> Result<Value> {
        let url = self.api_url(format_args!("/channels/{channel_id}/messages"));
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth_header())
            .json(payload)
            .send()
            .await
            .map_err(|e| dc_err(format!("Discord send message failed: {e}")))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(dc_err(format!(
                "Discord send message error ({status}): {text}"
            )));
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// Send a regular channel/DM message with a generated file attachment (used by Gateway mode).
    pub async fn send_channel_file(
        &self,
        channel_id: &str,
        content: &str,
        filename: &str,
        mime_type: &str,
        bytes: Vec<u8>,
    ) -> Result<Option<SentFile>> {
        let url = self.api_url(format_args!("/channels/{channel_id}/messages"));
        let payload = followup_file_payload(content);
        let file_part = Part::bytes(bytes)
            .file_name(filename.to_string())
            .mime_str(mime_type)
            .map_err(dc_err)?;
        let form = Form::new()
            .text("payload_json", payload.to_string())
            .part("files[0]", file_part);
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth_header())
            .multipart(form)
            .send()
            .await
            .map_err(|e| dc_err(format!("Discord send file failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(dc_err(format!(
                "Discord send file error ({status}): {body}"
            )));
        }
        Ok(read_sent_file(resp).await)
    }

    /// Download a Discord attachment URL; if expired (403/404) and message metadata exists,
    /// refreshes the signed URL via `GET /channels/{channel_id}/messages/{message_id}`.
    pub async fn download_attachment(
        &self,
        url: &str,
        channel_id: Option<&str>,
        message_id: Option<&str>,
        attachment_id: Option<&str>,
    ) -> Result<Vec<u8>> {
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| dc_err(format!("Gagal mengunduh lampiran Discord: {e}")))?;

        if resp.status().is_success() {
            let bytes = resp.bytes().await.map_err(dc_err)?;
            return Ok(bytes.to_vec());
        }

        // Try refreshing expired signed CDN URL if we have message context and bot token
        if let (Some(ch), Some(msg_id), Some(att_id)) = (channel_id, message_id, attachment_id) {
            if self.is_configured() {
                if let Ok(fresh_url) = self.fetch_attachment_url(ch, msg_id, att_id).await {
                    let retry = self
                        .http
                        .get(&fresh_url)
                        .send()
                        .await
                        .map_err(|e| dc_err(format!("Retry download gagal: {e}")))?
                        .error_for_status()
                        .map_err(dc_err)?
                        .bytes()
                        .await
                        .map_err(dc_err)?;
                    return Ok(retry.to_vec());
                }
            }
        }

        Err(dc_err(format!(
            "Gagal mengunduh lampiran Discord (HTTP {})",
            resp.status()
        )))
    }

    /// A fresh signed CDN link to a file the bot sent before.
    pub async fn sent_file_url(
        &self,
        sent: &SentFile,
    ) -> std::result::Result<String, FileUrlError> {
        let url = self
            .fetch_attachment_url(&sent.channel_id, &sent.message_id, &sent.attachment_id)
            .await?;
        discord_cdn_url(&url)
            .ok_or_else(|| FileUrlError::unavailable("attachment URL is not on Discord's CDN"))
    }

    async fn fetch_attachment_url(
        &self,
        channel_id: &str,
        message_id: &str,
        attachment_id: &str,
    ) -> std::result::Result<String, FileUrlError> {
        let url = self.api_url(format_args!("/channels/{channel_id}/messages/{message_id}"));
        let resp = self
            .http
            .get(&url)
            .timeout(FILE_URL_TIMEOUT)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(FileUrlError::unavailable)?;
        match resp.status().as_u16() {
            404 => return Err(FileUrlError::Deleted),
            403 => return Err(FileUrlError::NoAccess),
            _ => {}
        }
        let msg: DiscordMessage = resp
            .error_for_status()
            .map_err(FileUrlError::unavailable)?
            .json()
            .await
            .map_err(FileUrlError::unavailable)?;
        // The message can outlive its file: attachments can be removed on their own.
        msg.attachments
            .into_iter()
            .find(|a| a.id == attachment_id)
            .map(|a| a.url)
            .ok_or(FileUrlError::Deleted)
    }

    /// Fetch the Gateway WebSocket URL and the session limit (`GET /gateway/bot`).
    pub async fn get_gateway_info(
        &self,
        timeout: std::time::Duration,
    ) -> std::result::Result<GatewayInfo, GatewayInfoError> {
        let unavailable = |err: reqwest::Error| GatewayInfoError::Unavailable(err.to_string());
        let resp = self
            .http
            .get(self.api_url("/gateway/bot"))
            .header("Authorization", self.auth_header())
            .timeout(timeout)
            .send()
            .await
            .map_err(unavailable)?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(GatewayInfoError::Unauthorized);
        }
        let resp = resp.error_for_status().map_err(unavailable)?;
        let body: Value = resp.json().await.map_err(unavailable)?;
        let url = body["url"].as_str().ok_or_else(|| {
            GatewayInfoError::Unavailable("Discord tidak mengembalikan gateway url".into())
        })?;
        // Without a readable limit the bot still connects, as there is nothing to wait for.
        let limit = &body["session_start_limit"];
        Ok(GatewayInfo {
            url: url.into(),
            session_start_limit: limit["remaining"].as_u64().map(|remaining| SessionStartLimit {
                remaining,
                reset_after: limit["reset_after"].as_u64().unwrap_or(0),
            }),
        })
    }

    /// Bulk-register slash commands (guild-specific if `guild_id` is non-empty, otherwise global).
    pub async fn register_commands(&self, guild_id: Option<&str>) -> Result<Value> {
        if self.application_id.trim().is_empty() {
            return Err(dc_err("DISCORD_APPLICATION_ID belum diset di .env"));
        }
        let url = match guild_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(gid) => self.api_url(format_args!(
                "/applications/{}/guilds/{gid}/commands",
                self.application_id.trim()
            )),
            None => self.api_url(format_args!(
                "/applications/{}/commands",
                self.application_id.trim()
            )),
        };
        let cmds = slash_commands_definition();
        let resp = self
            .http
            .put(&url)
            .header("Authorization", self.auth_header())
            .json(&cmds)
            .send()
            .await
            .map_err(|e| dc_err(format!("Gagal mendaftarkan slash commands: {e}")))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(dc_err(format!(
                "Discord register commands error ({status}): {text}"
            )));
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn verifies_valid_and_rejects_tampered_discord_signature() {
        let secret = [7u8; 32];
        let signing_key = SigningKey::from_bytes(&secret);
        let pk_hex = hex::encode(signing_key.verifying_key().as_bytes());
        let ts = "1734567890";
        let body = br#"{"type":1}"#;

        let mut msg = Vec::new();
        msg.extend_from_slice(ts.as_bytes());
        msg.extend_from_slice(body);
        let sig_hex = hex::encode(signing_key.sign(&msg).to_bytes());

        assert!(verify_discord_signature(&pk_hex, &sig_hex, ts, body));
        assert!(!verify_discord_signature(&pk_hex, &sig_hex, ts, br#"{"type":2}"#));
        assert!(!verify_discord_signature(&pk_hex, "deadbeef", ts, body));
    }

    #[test]
    fn only_exact_discord_cdn_hosts_are_redirect_targets() {
        for url in [
            "https://cdn.discordapp.com/attachments/1/2/a.pdf?ex=1&is=2&hm=3",
            "https://media.discordapp.net/attachments/1/2/a.pdf",
        ] {
            assert_eq!(discord_cdn_url(url).as_deref(), Some(url));
        }
        for url in [
            "http://cdn.discordapp.com/a.pdf",
            "https://cdn.discordapp.com.evil.test/a.pdf",
            "https://evil.test/cdn.discordapp.com/a.pdf",
            "https://cdn.discordapp.com@evil.test/a.pdf",
            "https://user:pw@cdn.discordapp.com/a.pdf",
            "https://cdn.discordapp.com:8443/a.pdf",
            "https://discordapp.com/a.pdf",
            "https://x.cdn.discordapp.com/a.pdf",
            "https://evil.test\\@cdn.discordapp.com/a.pdf",
            "//cdn.discordapp.com/a.pdf",
            "javascript:alert(1)",
            "",
        ] {
            assert_eq!(discord_cdn_url(url), None, "{url}");
        }
    }

    #[test]
    fn select_menu_json_respects_discord_limits() {
        let select = SelectDef {
            custom_id: "pilih_dokumen".into(),
            placeholder: "Pilih".into(),
            options: (1..=30)
                .map(|n| (format!("{n}{}", "é".repeat(120)), format!("pilih:{n}:{n}")))
                .collect(),
        };
        let resp = msg_response_select("Halo", &select, true);
        assert_eq!(resp["type"], CALLBACK_CHANNEL_MESSAGE);
        assert_eq!(resp["data"]["flags"], FLAG_EPHEMERAL);
        assert_eq!(resp["data"]["content"], "Halo");
        let row = &resp["data"]["components"][0];
        assert_eq!(row["type"], 1);
        let menu = &row["components"][0];
        assert_eq!(menu["type"], COMPONENT_STRING_SELECT);
        assert_eq!(menu["custom_id"], "pilih_dokumen");
        assert_eq!(menu["placeholder"], "Pilih");
        let options = menu["options"].as_array().unwrap();
        assert_eq!(options.len(), 25);
        assert_eq!(options[0]["value"], "pilih:1:1");
        assert_eq!(options[0]["label"].as_str().unwrap().chars().count(), 100);

        let public = msg_response_select("Halo", &select, false);
        assert!(public["data"].get("flags").is_none());
    }

    #[test]
    fn file_followup_is_public() {
        let payload = followup_file_payload("**D2P** selesai!");
        assert_eq!(payload["content"], "**D2P** selesai!");
        assert!(payload.get("flags").is_none(), "{payload}");
        // A public caption never pings anyone, whatever a filled-in field says.
        assert_eq!(
            payload["allowed_mentions"],
            json!({ "parse": [] }),
            "{payload}"
        );
    }
}
