use std::collections::HashMap;
use std::future::Future;
use std::ops::RangeInclusive;
use std::panic::AssertUnwindSafe;
use std::time::{Duration, Instant};

use futures_util::{FutureExt, SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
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

/// After this many attempts at the session's own address, resume at the normal one.
const RESUME_URL_ATTEMPTS: usize = 3;

/// This many connections in a row on which Discord never answered RESUME mean the session is
/// lost, even if Discord doesn't say so (op 9).
const MAX_UNANSWERED_RESUMES: usize = 5;

/// A session that needed this many reconnects without a stable connection is given up, whatever
/// the reason.
const MAX_SESSION_RECONNECTS: usize = 8;

/// Pace of the attempts after a fatal cause in `serve`, and of the ERROR about it.
const FATAL_RETRY: Duration = Duration::from_secs(5 * 60);
const FATAL_LOG_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Wait before the Gateway loop is started again after a panic.
const PANIC_RESTART_WAIT: Duration = Duration::from_secs(60);

/// How long one message may hold up the next ones of the same user.
const MESSAGE_TURN: Duration = Duration::from_secs(60);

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
    /// Limit from HELLO until Discord answers IDENTIFY or RESUME.
    pub answer_timeout: Duration,
    /// How long a connection must stay online before the waits start from the beginning again.
    pub stable_after: Duration,
    pub on_fatal: OnFatal,
    /// Also resume at addresses that are not Discord's. The bot token is sent there.
    pub any_resume_url: bool,
}

/// What the loop does about a cause that reconnecting can't fix, such as a rejected token.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub enum OnFatal {
    /// Return the cause.
    Stop,
    /// Keep trying at this slow pace, so the bot comes back once the owner fixed the cause.
    RetryEvery(Duration),
}

impl Default for GatewayOptions {
    fn default() -> Self {
        Self {
            backoff: [0, 1, 2, 5, 10, 30, 60].map(Duration::from_secs),
            new_session_wait: Duration::from_secs(1)..=Duration::from_secs(5),
            io_timeout: Duration::from_secs(15),
            answer_timeout: Duration::from_secs(60),
            stable_after: Duration::from_secs(60),
            on_fatal: OnFatal::Stop,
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
    run_with_policy(settings, OnFatal::Stop).await
}

/// [`run_gateway_loop`] for the web server: never gives up, since nobody would start it again.
pub async fn serve_gateway(settings: BotSettings) {
    let run = || run_with_policy(settings.clone(), OnFatal::RetryEvery(FATAL_RETRY));
    let _ = restart_after_panic(run, PANIC_RESTART_WAIT).await;
}

async fn run_with_policy(settings: BotSettings, on_fatal: OnFatal) -> laravel::Error {
    let dc = DiscordClient::new(settings.token.clone(), settings.application_id.clone());
    let options = GatewayOptions {
        on_fatal,
        ..GatewayOptions::default()
    };
    run_gateway_loop_with(dc, settings, options).await
}

/// Runs `start` until it returns, again after `wait` each time it panics.
async fn restart_after_panic<F: Future>(start: impl Fn() -> F, wait: Duration) -> F::Output {
    loop {
        // Every run starts from scratch, so nothing half-changed is seen again.
        if let Ok(output) = AssertUnwindSafe(start()).catch_unwind().await {
            return output;
        }
        tracing::error!(
            wait_seconds = wait.as_secs(),
            "Gateway Discord berhenti karena kesalahan internal (panic), dijalankan lagi sebentar lagi"
        );
        tokio::time::sleep(wait).await;
    }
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
        awaiting_answer: false,
        online_since: None,
        offline_since: None,
        fatal_logged: None,
        messages: MessageQueue::default(),
    };
    loop {
        let ended = gateway.run_connection().await;
        match gateway.plan_reconnect(ended) {
            Ok(delay) => tokio::time::sleep(delay).await,
            Err(advice) => return laravel::Error::msg(advice),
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
    /// Reconnecting can't help until the owner fixes something. Says how to fix it.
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
    /// Reconnects in a row for this session without a stable connection.
    reconnects: usize,
    /// Connections in a row on which Discord never answered RESUME.
    unanswered: usize,
}

impl Session {
    fn is_worn_out(&self) -> bool {
        self.unanswered >= MAX_UNANSWERED_RESUMES || self.reconnects >= MAX_SESSION_RECONNECTS
    }
}

struct Gateway {
    dc: DiscordClient,
    settings: BotSettings,
    options: GatewayOptions,
    /// The normal Gateway address, once known.
    url: Option<String>,
    session: Option<Session>,
    /// Reconnects in a row without a stable connection.
    reconnects: usize,
    /// Connected, but Discord has not sent READY, RESUMED or a replayed event yet.
    awaiting_answer: bool,
    /// Time of READY or RESUMED on the current connection.
    online_since: Option<Instant>,
    offline_since: Option<Instant>,
    /// The last fatal cause logged as ERROR, and when.
    fatal_logged: Option<(&'static str, Instant)>,
    messages: MessageQueue,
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
                .filter(|_| session.reconnects <= RESUME_URL_ATTEMPTS);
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
        self.awaiting_answer = true;
        // Heartbeats alone don't show that Discord accepted IDENTIFY or RESUME. Counts from HELLO.
        let answer_limit = tokio::time::sleep(self.options.answer_timeout);
        tokio::pin!(answer_limit);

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
                () = &mut answer_limit, if interval.is_some() && self.awaiting_answer => {
                    close(&mut socket, io_timeout).await;
                    return Ended::lost("Discord tidak menjawab IDENTIFY atau RESUME");
                }
            };

            let text = match frame {
                Some(Ok(Message::Text(text))) => text,
                // Returning drops the socket before the close frame is echoed, so Discord never
                // gets a 1000 or 1001 back.
                Some(Ok(Message::Close(frame))) => return Ended::closed(frame),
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
                    let now = tokio::time::Instant::now();
                    timer.as_mut().reset(now + first);
                    answer_limit
                        .as_mut()
                        .reset(now + self.options.answer_timeout);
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
                    close(&mut socket, io_timeout).await;
                    return Ended {
                        next: Next::after_invalid_session(payload["d"].as_bool() == Some(true)),
                        by_discord: true,
                        invalid_session: true,
                        ..Ended::lost("sesi ditolak Discord")
                    };
                }
                Some(0) => {
                    self.awaiting_answer = false;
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
        if let Some(session) = &mut self.session {
            session.unanswered = 0;
            session.seq = seq.unwrap_or(session.seq);
        }
        match payload["t"].as_str().unwrap_or("") {
            "READY" => {
                self.session = data["session_id"].as_str().map(|id| Session {
                    id: id.to_string(),
                    resume_url: self.resume_url(&data["resume_gateway_url"]),
                    seq: seq.unwrap_or(0),
                    reconnects: 0,
                    unanswered: 0,
                });
                let bot = data["user"]["username"].as_str().unwrap_or("bot");
                let offline_seconds = self.back_online();
                tracing::info!(bot, offline_seconds, "Discord Gateway READY!");
            }
            "RESUMED" => {
                let offline_seconds = self.back_online();
                tracing::info!(offline_seconds, "Gateway RESUMED");
            }
            event => handle_event(&self.dc, &self.settings, &mut self.messages, event, data),
        }
    }

    /// Returns how long the bot was offline, in seconds.
    fn back_online(&mut self) -> Option<f64> {
        self.online_since = Some(Instant::now());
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

    /// How long to wait before the next connection, or why there won't be one. Every connection
    /// and every failed attempt ends here, so this is the only place that counts them.
    fn plan_reconnect(&mut self, ended: Ended) -> Result<Duration, &'static str> {
        self.offline_since.get_or_insert_with(Instant::now);
        // READY or RESUMED alone is not enough: a connection that drops right after it, again
        // and again, must not reconnect in a tight loop.
        let stable = self
            .online_since
            .take()
            .is_some_and(|since| since.elapsed() >= self.options.stable_after);
        if stable {
            self.reconnects = 0;
        }
        let unanswered = std::mem::take(&mut self.awaiting_answer);
        if let Some(session) = &mut self.session {
            if stable {
                session.reconnects = 0;
            }
            session.unanswered += usize::from(unanswered);
        }

        match ended.next {
            Next::Fatal(advice) => {
                self.session = None;
                return self.plan_after_fatal(advice);
            }
            Next::Identify => self.session = None,
            Next::Resume => {
                if self.session.as_ref().is_some_and(Session::is_worn_out) {
                    self.session = None;
                }
            }
        }
        if let Some(session) = &mut self.session {
            session.reconnects += 1;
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

    fn plan_after_fatal(&mut self, advice: &'static str) -> Result<Duration, &'static str> {
        let OnFatal::RetryEvery(wait) = self.options.on_fatal else {
            tracing::error!("Gateway Discord berhenti: {advice}");
            return Err(advice);
        };
        let retry_seconds = wait.as_secs();
        let now = Instant::now();
        if fatal_is_news(self.fatal_logged, advice, now) {
            self.fatal_logged = Some((advice, now));
            tracing::error!(
                retry_seconds,
                "Gateway Discord tidak bisa tersambung: {advice}"
            );
        } else {
            tracing::warn!(
                retry_seconds,
                "Gateway Discord masih tidak bisa tersambung: {advice}"
            );
        }
        Ok(wait)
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

/// Whether a fatal cause deserves an ERROR: not when the same one was logged within the hour.
fn fatal_is_news(
    logged: Option<(&'static str, Instant)>,
    advice: &'static str,
    now: Instant,
) -> bool {
    logged.is_none_or(|(last, at)| last != advice || now.duration_since(at) >= FATAL_LOG_INTERVAL)
}

/// How long to wait before the session limit is checked again; `None` when there are enough left.
fn session_limit_wait(limit: &SessionStartLimit) -> Option<Duration> {
    if limit.remaining > SESSION_START_RESERVE {
        return None;
    }
    let reset_after = match limit.reset_after {
        // Discord gave no time to wait for.
        0 => Duration::from_secs(60),
        // At least a second, so a limit that stays low is not checked in a tight loop.
        ms => Duration::from_millis(ms.max(1000)),
    };
    // Checking again costs no session, and the limit may be reset early.
    Some(reset_after.min(Duration::from_secs(60 * 60)))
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

/// Handles the messages of each user one after another. A replay delivers them all at once, and
/// each builds on the one before: an answer goes to the next open field, a document takes the
/// photos saved so far.
#[derive(Default)]
struct MessageQueue {
    /// The newest turn of each user; it ends after all turns before it.
    last_turns: HashMap<String, JoinHandle<()>>,
}

impl MessageQueue {
    /// Runs `work` in the background after the earlier messages of `user`. Work that takes
    /// longer than `turn` goes on, but no longer holds up the next message.
    fn push(
        &mut self,
        user: String,
        turn: Duration,
        work: impl Future<Output = ()> + Send + 'static,
    ) {
        self.last_turns.retain(|_, turn| !turn.is_finished());
        let previous = self.last_turns.remove(&user);
        let this_turn = laravel::task::spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            // In a task of its own, so a panic ends neither this turn's order nor the next turn.
            let work = laravel::task::spawn(work);
            let _ = tokio::time::timeout(turn, work).await;
        });
        self.last_turns.insert(user, this_turn);
    }
}

/// Starts handling one event in the background.
fn handle_event(
    dc: &DiscordClient,
    settings: &BotSettings,
    messages: &mut MessageQueue,
    event: &str,
    data: &Value,
) {
    match event {
        "MESSAGE_CREATE" => {
            if let Ok(msg) = serde_json::from_value::<DiscordMessage>(data.clone()) {
                let dc_clone = dc.clone();
                let settings_clone = settings.clone();
                messages.push(msg.author.id.clone(), MESSAGE_TURN, async move {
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
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::mpsc;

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
        assert_eq!(wait(0, 3), Some(Duration::from_secs(1)));
        assert_eq!(wait(0, 0), Some(Duration::from_secs(60)));
        assert_eq!(wait(0, 86_400_000), Some(Duration::from_secs(3600)));
    }

    #[test]
    fn a_fatal_cause_is_an_error_once_an_hour() {
        let logged = Instant::now();
        let after = |seconds| logged + Duration::from_secs(seconds);
        assert!(fatal_is_news(None, TOKEN_REJECTED, logged));
        let last = Some((TOKEN_REJECTED, logged));
        assert!(!fatal_is_news(last, TOKEN_REJECTED, after(300)));
        assert!(fatal_is_news(last, TOKEN_REJECTED, after(3600)));
        assert!(fatal_is_news(last, "sebab lain", after(300)));
    }

    #[tokio::test]
    async fn the_loop_starts_again_after_a_panic() {
        let runs = AtomicUsize::new(0);
        let run = || async {
            let run = runs.fetch_add(1, Ordering::SeqCst) + 1;
            assert!(run == 3, "panic of run {run}, part of the test");
            run
        };
        assert_eq!(restart_after_panic(run, Duration::from_millis(1)).await, 3);
    }

    /// Queues work for `user` that reports `name` when it is done.
    fn push(
        queue: &mut MessageQueue,
        done: &mpsc::UnboundedSender<&'static str>,
        user: &str,
        name: &'static str,
        work: impl Future<Output = ()> + Send + 'static,
    ) {
        let done = done.clone();
        queue.push(user.into(), Duration::from_millis(300), async move {
            work.await;
            let _ = done.send(name);
        });
    }

    #[laravel::test(app = crate::testing::create)]
    async fn messages_of_one_user_take_turns() {
        let mut queue = MessageQueue::default();
        let (done, mut finished) = mpsc::unbounded_channel();
        push(
            &mut queue,
            &done,
            "a",
            "a slow",
            tokio::time::sleep(Duration::from_millis(100)),
        );
        push(&mut queue, &done, "a", "a panics", async {
            panic!("part of the test")
        });
        push(&mut queue, &done, "a", "a after the panic", async {});
        push(&mut queue, &done, "b", "b", async {});
        // Another user doesn't wait; the panicking message never finishes.
        for expected in ["b", "a slow", "a after the panic"] {
            assert_eq!(finished.recv().await, Some(expected));
        }

        // Work that never ends holds up the others only for its turn, and they keep their order.
        push(&mut queue, &done, "a", "a stuck", std::future::pending());
        push(
            &mut queue,
            &done,
            "a",
            "a slow",
            tokio::time::sleep(Duration::from_millis(50)),
        );
        push(&mut queue, &done, "a", "a last", async {});
        for expected in ["a slow", "a last"] {
            assert_eq!(finished.recv().await, Some(expected));
        }

        // Finished turns are forgotten.
        for turn in queue.last_turns.values_mut() {
            let _ = turn.await;
        }
        push(&mut queue, &done, "c", "c", async {});
        assert_eq!(queue.last_turns.keys().collect::<Vec<_>>(), ["c"]);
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
