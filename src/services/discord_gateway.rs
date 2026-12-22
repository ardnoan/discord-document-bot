use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::config::services::BotSettings;
use crate::services::bot_handler;
use crate::services::discord::{
    DiscordClient, DiscordInteraction, DiscordMessage, GatewayInfoError, SessionStartLimit,
};

// Gateway intents: GUILDS (1) | GUILD_MESSAGES (512) | DIRECT_MESSAGES (4096) | MESSAGE_CONTENT (32768)
const GATEWAY_INTENTS: u64 = 1 | (1 << 9) | (1 << 12) | (1 << 15);

/// Close code for connections the bot gives up on. With 1000 or 1001 Discord would end the
/// session, and there would be nothing left to resume.
const CLOSE_KEEPING_SESSION: u16 = 4000;

/// Don't start a session when this many or fewer are left for the day: Discord resets the bot
/// token when the limit is exceeded.
const SESSION_START_RESERVE: u64 = 5;

/// After this many failed attempts at the session's own address, resume at the normal one.
const RESUME_URL_ATTEMPTS: usize = 3;

/// Discord ending this many RESUMEs in a row without a single event means the session is lost,
/// even if it never says so (op 9).
const MAX_REFUSED_RESUMES: usize = 5;

const TOKEN_REJECTED: &str = "DISCORD_BOT_TOKEN salah atau sudah di-reset. Salin token baru dari tab Bot di Discord Developer Portal, lalu jalankan ulang bot.";

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Waiting times and address rules of the Gateway loop. Production always uses the default;
/// tests shorten the waits. No setting can change these.
#[doc(hidden)]
pub struct GatewayOptions {
    /// Wait before each reconnect in a row, the last one repeating.
    pub backoff: [Duration; 7],
    /// Random wait before a new session, and after Discord rejected one (op 9).
    pub new_session_wait: RangeInclusive<Duration>,
    /// Limit for connecting, for HELLO to arrive, and for each write.
    pub io_timeout: Duration,
    /// Also resume at addresses that are not Discord's. The bot token is sent there.
    pub any_resume_url: bool,
}

impl Default for GatewayOptions {
    fn default() -> Self {
        Self {
            backoff: [0, 1, 2, 5, 10, 30, 60].map(Duration::from_secs),
            new_session_wait: Duration::from_secs(1)..=Duration::from_secs(5),
            io_timeout: Duration::from_secs(15),
            any_resume_url: false,
        }
    }
}

/// Runs a persistent Discord Gateway WebSocket loop with heartbeat and automatic reconnect.
/// Great for local development (no ngrok) or always-on VPS, allowing direct drag-and-drop
/// photo uploads in DM/channels plus instant handling of slash commands & buttons.
///
/// After a lost connection the session is resumed, and Discord replays what was missed.
/// Returns only when reconnecting can't help, with the cause and how to fix it (already logged).
pub async fn run_gateway_loop(settings: BotSettings) -> laravel::Error {
    let dc = DiscordClient::new(settings.token.clone(), settings.application_id.clone());
    run_gateway_loop_with(dc, settings, GatewayOptions::default()).await
}

/// [`run_gateway_loop`] with another client and other waits. For tests only.
#[doc(hidden)]
pub async fn run_gateway_loop_with(
    dc: DiscordClient,
    settings: BotSettings,
    options: GatewayOptions,
) -> laravel::Error {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let mut gateway = Gateway {
        dc,
        settings,
        options,
        url: None,
        session: None,
        reconnects: 0,
        refused_resumes: 0,
        offline_since: None,
    };
    loop {
        let ended = gateway.run_connection().await;
        match gateway.plan_reconnect(ended) {
            Ok(delay) => tokio::time::sleep(delay).await,
            Err(advice) => {
                tracing::error!("Gateway Discord berhenti: {advice}");
                return laravel::Error::msg(advice);
            }
        }
    }
}

/// What to do after a connection ended.
#[derive(Debug, PartialEq)]
enum Next {
    /// Continue the session, if there is one.
    Resume,
    /// The session is gone: start a new one.
    Identify,
    /// Reconnecting can't help. Says how to fix it.
    Fatal(&'static str),
}

impl Next {
    fn after_close(code: Option<u16>) -> Self {
        match code {
            Some(4004) => Self::Fatal(TOKEN_REJECTED),
            Some(4010 | 4011) => Self::Fatal(
                "Discord meminta sharding, yang belum didukung bot ini. Kurangi jumlah server yang memakai bot.",
            ),
            Some(4012) => Self::Fatal(
                "Versi Gateway yang dipakai bot tidak didukung Discord lagi. Perbarui bot ke versi terbaru.",
            ),
            Some(4013) => Self::Fatal(
                "Discord tidak mengenali intent yang diminta bot. Perbarui bot ke versi terbaru.",
            ),
            Some(4014) => Self::Fatal(
                "Intent belum diizinkan. Aktifkan Message Content Intent di tab Bot di Discord Developer Portal, lalu jalankan ulang bot.",
            ),
            Some(4007 | 4009) => Self::Identify,
            // 1000 and 1001 only end the session when the bot sends them.
            _ => Self::Resume,
        }
    }

    /// Op 9: `d` says whether the session can still be resumed.
    fn after_invalid_session(resumable: bool) -> Self {
        if resumable {
            Self::Resume
        } else {
            Self::Identify
        }
    }
}

/// How a connection ended.
struct Ended {
    next: Next,
    reason: String,
    /// Discord ended it, rather than the network or the bot.
    by_discord: bool,
    /// Discord said the session is invalid (op 9) and wants a pause before the next attempt.
    invalid_session: bool,
}

impl Ended {
    /// The connection failed; the session is unharmed.
    fn lost(reason: impl Into<String>) -> Self {
        Self {
            next: Next::Resume,
            reason: reason.into(),
            by_discord: false,
            invalid_session: false,
        }
    }

    fn closed(frame: Option<CloseFrame>) -> Self {
        let code = frame.as_ref().map(|f| u16::from(f.code));
        let reason = match &frame {
            Some(f) => format!("ditutup Discord ({} {})", f.code, f.reason),
            None => "ditutup Discord tanpa kode".into(),
        };
        Self {
            next: Next::after_close(code),
            by_discord: true,
            ..Self::lost(reason)
        }
    }
}

/// What Discord needs to continue a session. Neither the id nor the address may be logged.
struct Session {
    id: String,
    /// Where to resume; `None` when Discord gave no address the token may be sent to.
    resume_url: Option<String>,
    /// Number of the last event received.
    seq: i64,
}

struct Gateway {
    dc: DiscordClient,
    settings: BotSettings,
    options: GatewayOptions,
    /// The normal Gateway address, once known.
    url: Option<String>,
    session: Option<Session>,
    /// Reconnects since the last READY or RESUMED.
    reconnects: usize,
    /// RESUMEs in a row that Discord ended without sending any event.
    refused_resumes: usize,
    offline_since: Option<Instant>,
}

impl Gateway {
    /// Connects once and handles events until the connection ends.
    async fn run_connection(&mut self) -> Ended {
        let url = match self.next_url().await {
            Ok(url) => url,
            Err(ended) => return ended,
        };
        tracing::info!(
            resume = self.session.is_some(),
            "Connecting to Discord Gateway..."
        );
        match tokio::time::timeout(self.options.io_timeout, connect_async(&url)).await {
            Ok(Ok((socket, _))) => self.handle_connection(socket).await,
            Ok(Err(err)) => Ended::lost(format!("gagal tersambung: {err}")),
            Err(_) => Ended::lost("gagal tersambung: waktu habis"),
        }
    }

    /// Where to connect: the session's own address to resume, else the normal one.
    async fn next_url(&mut self) -> Result<String, Ended> {
        if let Some(session) = &self.session {
            let own_url = session
                .resume_url
                .as_ref()
                .filter(|_| self.reconnects <= RESUME_URL_ATTEMPTS);
            if let Some(url) = own_url.or(self.url.as_ref()) {
                return Ok(url.clone());
            }
        }
        // A new session, which counts towards the daily limit.
        loop {
            let info = match self.dc.get_gateway_info(self.options.io_timeout).await {
                Ok(info) => info,
                Err(GatewayInfoError::Unauthorized) => {
                    return Err(Ended {
                        next: Next::Fatal(TOKEN_REJECTED),
                        ..Ended::lost("token ditolak")
                    });
                }
                Err(GatewayInfoError::Unavailable(reason)) => {
                    return Err(Ended::lost(format!(
                        "alamat Gateway tidak didapat: {reason}"
                    )));
                }
            };
            let Some(url) = gateway_address(&info.url) else {
                return Err(Ended::lost("alamat Gateway dari Discord tidak valid"));
            };
            let Some(wait) = info
                .session_start_limit
                .as_ref()
                .and_then(session_limit_wait)
            else {
                self.url = Some(url.clone());
                return Ok(url);
            };
            tracing::warn!(
                wait_seconds = wait.as_secs(),
                "Jatah sesi Gateway hari ini hampir habis, bot menunggu sampai jatahnya direset"
            );
            tokio::time::sleep(wait).await;
        }
    }

    async fn handle_connection(&mut self, mut socket: Socket) -> Ended {
        let io_timeout = self.options.io_timeout;
        // Unknown until HELLO. The timer first limits the wait for HELLO, then paces heartbeats.
        let mut interval: Option<Duration> = None;
        let timer = tokio::time::sleep(io_timeout);
        tokio::pin!(timer);
        let mut awaiting_ack = false;
        // RESUME sent, and nothing received since.
        let mut resuming = false;

        loop {
            let frame = tokio::select! {
                // Reading goes first, so an answer that already arrived counts before the
                // next heartbeat is judged.
                biased;
                frame = socket.next() => frame,
                () = &mut timer => {
                    let Some(interval) = interval else {
                        close(&mut socket, io_timeout).await;
                        return Ended::lost("Discord tidak mengirim HELLO");
                    };
                    if awaiting_ack {
                        close(&mut socket, io_timeout).await;
                        return Ended::lost("heartbeat tidak dibalas");
                    }
                    if let Err(ended) = send(&mut socket, &self.heartbeat(), io_timeout).await {
                        return ended;
                    }
                    awaiting_ack = true;
                    timer.as_mut().reset(tokio::time::Instant::now() + interval);
                    continue;
                }
            };

            let text = match frame {
                Some(Ok(Message::Text(text))) => text,
                // Returning drops the socket before the close frame is echoed, so Discord never
                // gets a 1000 or 1001 back.
                Some(Ok(Message::Close(frame))) => {
                    self.count_refused_resume(resuming);
                    return Ended::closed(frame);
                }
                Some(Ok(_)) => continue,
                Some(Err(err)) => return Ended::lost(format!("koneksi putus: {err}")),
                None => return Ended::lost("koneksi putus"),
            };
            let Ok(payload) = serde_json::from_str::<Value>(&text) else {
                continue;
            };

            match payload["op"].as_u64() {
                // HELLO: start heartbeat + send RESUME or IDENTIFY
                Some(10) if interval.is_none() => {
                    let every = payload["d"]["heartbeat_interval"]
                        .as_u64()
                        .filter(|ms| *ms > 0)
                        .unwrap_or(41_250);
                    let every = Duration::from_millis(every);
                    interval = Some(every);
                    // Discord asks for a random first beat, so bots don't all beat at once.
                    let first = every.mul_f64(fastrand::f64());
                    timer.as_mut().reset(tokio::time::Instant::now() + first);
                    resuming = self.session.is_some();
                    if let Err(ended) = send(&mut socket, &self.greeting(), io_timeout).await {
                        return ended;
                    }
                }
                // Heartbeat requested immediately
                Some(1) => {
                    if let Err(ended) = send(&mut socket, &self.heartbeat(), io_timeout).await {
                        return ended;
                    }
                }
                Some(11) => awaiting_ack = false,
                Some(7) => {
                    close(&mut socket, io_timeout).await;
                    return Ended {
                        by_discord: true,
                        ..Ended::lost("Discord meminta sambung ulang")
                    };
                }
                Some(9) => {
                    self.count_refused_resume(resuming);
                    close(&mut socket, io_timeout).await;
                    return Ended {
                        next: Next::after_invalid_session(payload["d"].as_bool() == Some(true)),
                        by_discord: true,
                        invalid_session: true,
                        ..Ended::lost("sesi ditolak Discord")
                    };
                }
                Some(0) => {
                    resuming = false;
                    self.refused_resumes = 0;
                    self.handle_dispatch(&payload);
                }
                _ => {}
            }
        }
    }

    /// Handles one event. The sequence number moves along with it and nothing in between can
    /// fail or wait, so a RESUME never asks for an event that was already handled.
    fn handle_dispatch(&mut self, payload: &Value) {
        let data = &payload["d"];
        let seq = payload["s"].as_i64();
        if let (Some(session), Some(seq)) = (&mut self.session, seq) {
            session.seq = seq;
        }
        match payload["t"].as_str().unwrap_or("") {
            "READY" => {
                self.session = data["session_id"].as_str().map(|id| Session {
                    id: id.to_string(),
                    resume_url: self.resume_url(&data["resume_gateway_url"]),
                    seq: seq.unwrap_or(0),
                });
                let bot = data["user"]["username"].as_str().unwrap_or("bot");
                let offline_seconds = self.back_online();
                tracing::info!(bot, offline_seconds, "Discord Gateway READY!");
            }
            "RESUMED" => {
                let offline_seconds = self.back_online();
                tracing::info!(offline_seconds, "Gateway RESUMED");
            }
            event => handle_event(&self.dc, &self.settings, event, data),
        }
    }

    /// Resets the waits. Returns how long the bot was offline, in seconds.
    fn back_online(&mut self) -> Option<f64> {
        self.reconnects = 0;
        let offline = self.offline_since.take()?.elapsed();
        Some((offline.as_secs_f64() * 10.0).round() / 10.0)
    }

    /// The address to resume a new session at, if the bot token may be sent there.
    fn resume_url(&self, url: &Value) -> Option<String> {
        let trusted = url
            .as_str()
            .filter(|url| self.options.any_resume_url || is_discord_gateway(url))
            .and_then(gateway_address);
        if trusted.is_none() {
            tracing::warn!(
                "resume_gateway_url dari Discord tidak valid, sesi akan dilanjutkan lewat alamat Gateway biasa"
            );
        }
        trusted
    }

    fn count_refused_resume(&mut self, resuming: bool) {
        if resuming {
            self.refused_resumes += 1;
        }
    }

    /// RESUME for the current session, or IDENTIFY for a new one.
    fn greeting(&self) -> Value {
        let token = self.settings.token.trim();
        match &self.session {
            Some(session) => json!({
                "op": 6,
                "d": { "token": token, "session_id": session.id, "seq": session.seq }
            }),
            None => json!({
                "op": 2,
                "d": {
                    "token": token,
                    "intents": GATEWAY_INTENTS,
                    "properties": {
                        "os": std::env::consts::OS,
                        "browser": "discord-doc-bot",
                        "device": "discord-doc-bot",
                    }
                }
            }),
        }
    }

    fn heartbeat(&self) -> Value {
        json!({ "op": 1, "d": self.session.as_ref().map(|s| s.seq) })
    }

    /// How long to wait before the next connection, or why there won't be one.
    fn plan_reconnect(&mut self, ended: Ended) -> Result<Duration, &'static str> {
        self.offline_since.get_or_insert_with(Instant::now);
        match ended.next {
            Next::Fatal(advice) => return Err(advice),
            Next::Identify => self.session = None,
            Next::Resume if self.refused_resumes >= MAX_REFUSED_RESUMES => self.session = None,
            Next::Resume => {}
        }
        if self.session.is_none() {
            self.refused_resumes = 0;
        }

        let pause = ended.invalid_session || self.session.is_none();
        let delay = reconnect_delay(&self.options, self.reconnects, pause, fastrand::f64());
        let resume = self.session.is_some();
        let (reason, delay_ms) = (ended.reason, delay.as_millis() as u64);
        // Discord moves connections several times a day; that is only news when it repeats.
        if self.reconnects == 0 && (resume || ended.by_discord) {
            tracing::info!(
                reason,
                resume,
                delay_ms,
                "Gateway terputus, menyambung lagi"
            );
        } else {
            tracing::warn!(
                reason,
                resume,
                delay_ms,
                "Gateway terputus, menyambung lagi"
            );
        }
        self.reconnects += 1;
        Ok(delay)
    }
}

/// Wait before reconnect number `reconnects` (from 0) in a row, plus up to 20% at random. With
/// `pause` it is at least a random moment of `new_session_wait`. `random` is between 0 and 1.
fn reconnect_delay(
    options: &GatewayOptions,
    reconnects: usize,
    pause: bool,
    random: f64,
) -> Duration {
    let step = options.backoff[reconnects.min(options.backoff.len() - 1)];
    let delay = step + step.mul_f64(0.2 * random);
    if !pause {
        return delay;
    }
    let (min, max) = (
        *options.new_session_wait.start(),
        *options.new_session_wait.end(),
    );
    delay.max(min + max.saturating_sub(min).mul_f64(random))
}

/// How long to wait before a new session may be started; `None` when there are enough left.
fn session_limit_wait(limit: &SessionStartLimit) -> Option<Duration> {
    // At least a second, so a limit that stays low is not checked in a tight loop.
    (limit.remaining <= SESSION_START_RESERVE)
        .then(|| Duration::from_millis(limit.reset_after.max(1000)))
}

/// Whether `url` is one of Discord's own Gateway servers, over TLS.
fn is_discord_gateway(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    let host = url.host_str().unwrap_or("");
    url.scheme() == "wss" && (host == "discord.gg" || host.ends_with(".discord.gg"))
}

/// The address to connect to for a Gateway URL from Discord.
fn gateway_address(url: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(url).ok()?;
    url.set_path("/");
    url.set_query(Some("v=10&encoding=json"));
    url.set_fragment(None);
    Some(url.into())
}

async fn send(socket: &mut Socket, payload: &Value, limit: Duration) -> Result<(), Ended> {
    let message = Message::Text(payload.to_string().into());
    match tokio::time::timeout(limit, socket.send(message)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(Ended::lost(format!("gagal mengirim: {err}"))),
        Err(_) => Err(Ended::lost("gagal mengirim: waktu habis")),
    }
}

/// Tells Discord the bot leaves this connection but keeps the session. Best effort and brief:
/// the connection may well be dead already.
async fn close(socket: &mut Socket, limit: Duration) {
    let frame = CloseFrame {
        code: CLOSE_KEEPING_SESSION.into(),
        reason: "reconnecting".into(),
    };
    let limit = limit.min(Duration::from_secs(2));
    let _ = tokio::time::timeout(limit, socket.send(Message::Close(Some(frame)))).await;
}

/// Starts handling one event in the background.
fn handle_event(dc: &DiscordClient, settings: &BotSettings, event: &str, data: &Value) {
    match event {
        "MESSAGE_CREATE" => {
            if let Ok(msg) = serde_json::from_value::<DiscordMessage>(data.clone()) {
                let dc_clone = dc.clone();
                let settings_clone = settings.clone();
                laravel::task::spawn(async move {
                    if let Err(err) =
                        bot_handler::handle_gateway_message(&dc_clone, &settings_clone, msg).await
                    {
                        tracing::error!(error = %err, "Failed handling MESSAGE_CREATE");
                    }
                });
            }
        }
        "INTERACTION_CREATE" => {
            if let Ok(inter) = serde_json::from_value::<DiscordInteraction>(data.clone()) {
                let dc_clone = dc.clone();
                let settings_clone = settings.clone();
                laravel::task::spawn(async move {
                    let iid = inter.id.clone();
                    let itoken = inter.token.clone();
                    match bot_handler::handle_interaction(&settings_clone, inter).await {
                        Ok(outcome) => {
                            let callback = dc_clone
                                .create_interaction_callback(&iid, &itoken, outcome.response)
                                .await;
                            match (callback, outcome.deferred) {
                                (Ok(()), Some(job)) => {
                                    bot_handler::run_deferred_job(&dc_clone, job).await;
                                }
                                (Ok(()), None) => {}
                                // Discord never got the reply, so `@original` does not
                                // exist and nobody would see the job's result.
                                (Err(err), job) => {
                                    tracing::warn!(
                                        error = %err,
                                        skipped_job = job.is_some(),
                                        "Gateway interaction callback failed; deferred job not run"
                                    );
                                    if let Some(job) = job {
                                        bot_handler::abandon_deferred_job(job).await;
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            tracing::error!(error = %err, "Gateway INTERACTION_CREATE failed");
                        }
                    }
                });
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_codes_decide_what_happens_next() {
        for code in [
            None,
            Some(1000),
            Some(1001),
            Some(1006),
            Some(4000),
            Some(4003),
            Some(4008),
        ] {
            assert_eq!(Next::after_close(code), Next::Resume, "{code:?}");
        }
        for code in [4007, 4009] {
            assert_eq!(Next::after_close(Some(code)), Next::Identify, "{code}");
        }
        for code in [4004, 4010, 4011, 4012, 4013, 4014] {
            assert!(
                matches!(Next::after_close(Some(code)), Next::Fatal(_)),
                "{code}"
            );
        }
        assert_eq!(Next::after_invalid_session(true), Next::Resume);
        assert_eq!(Next::after_invalid_session(false), Next::Identify);
    }

    #[test]
    fn waits_grow_with_each_reconnect() {
        let options = GatewayOptions::default();
        let seconds = |reconnects, pause, random| {
            reconnect_delay(&options, reconnects, pause, random).as_secs_f64()
        };
        let steps: Vec<f64> = (0..9).map(|n| seconds(n, false, 0.0)).collect();
        assert_eq!(steps, [0.0, 1.0, 2.0, 5.0, 10.0, 30.0, 60.0, 60.0, 60.0]);
        // The first reconnect has no delay at all, the others a little extra.
        assert_eq!(seconds(0, false, 1.0), 0.0);
        assert_eq!(seconds(6, false, 1.0), 72.0);
        // A new session waits 1 to 5 seconds, or longer when it keeps failing.
        assert_eq!(seconds(0, true, 0.0), 1.0);
        assert_eq!(seconds(0, true, 1.0), 5.0);
        assert_eq!(seconds(5, true, 0.5), 33.0);
    }

    #[test]
    fn new_sessions_wait_when_few_are_left() {
        let wait = |remaining, reset_after| {
            session_limit_wait(&SessionStartLimit {
                remaining,
                reset_after,
            })
        };
        assert_eq!(wait(6, 60_000), None);
        assert_eq!(wait(5, 60_000), Some(Duration::from_secs(60)));
        assert_eq!(wait(0, 60_000), Some(Duration::from_secs(60)));
        assert_eq!(wait(0, 0), Some(Duration::from_secs(1)));
    }

    #[test]
    fn the_token_only_goes_to_discord() {
        for url in [
            "wss://gateway.discord.gg",
            "wss://gateway-us-east1-b.discord.gg/",
            "wss://discord.gg",
        ] {
            assert!(is_discord_gateway(url), "{url}");
        }
        for url in [
            "ws://gateway.discord.gg",
            "https://gateway.discord.gg",
            "wss://evildiscord.gg",
            "wss://discord.gg.evil.example",
            "wss://gateway.discord.gg@evil.example",
            "wss://evil.example/?a=.discord.gg",
            "wss://evil.example#.discord.gg",
            "ws://127.0.0.1:1234",
            "",
        ] {
            assert!(!is_discord_gateway(url), "{url}");
        }
    }

    #[test]
    fn gateway_addresses_name_version_and_encoding() {
        for url in [
            "wss://a.discord.gg",
            "wss://a.discord.gg/",
            "wss://a.discord.gg/?v=9#x",
        ] {
            assert_eq!(
                gateway_address(url).as_deref(),
                Some("wss://a.discord.gg/?v=10&encoding=json")
            );
        }
        assert_eq!(gateway_address("bukan url"), None);
    }
}
