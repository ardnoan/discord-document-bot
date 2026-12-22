//! Koneksi Gateway terhadap server WebSocket tiruan: kapan bot melanjutkan sesi (RESUME), kapan
//! membuat sesi baru (IDENTIFY), dan kapan berhenti.

use std::time::{Duration, Instant};

use app::config::services::BotSettings;
use app::services::catalog;
use app::services::discord::DiscordClient;
use app::services::discord_gateway::{GatewayOptions, OnFatal, run_gateway_loop_with};
use app::services::seeder;
use laravel::db::{self, col, values};
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

#[path = "support/fake_discord.rs"]
#[allow(dead_code)]
mod fake_discord;
#[path = "support/fake_gateway.rs"]
mod fake_gateway;

use fake_discord::FakeDiscord;
use fake_gateway::{Connection, FakeGateway, NO_HEARTBEAT};

const GATEWAY_BOT: &str = "/gateway/bot";
const CHANNEL: &str = "555666777";
const ADMIN: &str = "809545341077946398";
const NEVER: Duration = Duration::from_secs(600);

/// Short waits, and resume URLs on 127.0.0.1 allowed.
fn quick() -> GatewayOptions {
    let short = Duration::from_millis(20);
    GatewayOptions {
        backoff: [Duration::ZERO, short, short, short, short, short, short],
        new_session_wait: short..=short * 2,
        io_timeout: Duration::from_secs(15),
        answer_timeout: NEVER,
        // Every connection that got READY or RESUMED counts as stable.
        stable_after: Duration::ZERO,
        on_fatal: OnFatal::Stop,
        any_resume_url: true,
    }
}

/// The running Gateway loop; stops when dropped.
struct Bot(JoinHandle<laravel::Error>);

impl Bot {
    fn start(discord: &FakeDiscord, options: GatewayOptions) -> Self {
        let settings = laravel::config().section::<BotSettings>().clone();
        let client = DiscordClient::with_api_base(
            settings.token.clone(),
            settings.application_id.clone(),
            discord.base(),
        );
        Self(laravel::task::spawn(async move {
            run_gateway_loop_with(client, settings, options).await
        }))
    }

    /// The error the loop stopped with.
    async fn stopped(&mut self) -> String {
        tokio::time::timeout(Duration::from_secs(20), &mut self.0)
            .await
            .expect("the loop should stop")
            .expect("the loop should not panic")
            .to_string()
    }
}

impl Drop for Bot {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Answer the next `GET /gateway/bot`. Each IDENTIFY uses up one of these.
fn allow_session(discord: &FakeDiscord, gateway: &FakeGateway, remaining: u64, reset_after: u64) {
    let body = json!({
        "url": gateway.url(),
        "shards": 1,
        "session_start_limit": {
            "total": 1000, "remaining": remaining, "reset_after": reset_after, "max_concurrency": 1
        }
    });
    discord.reply_next("GET", GATEWAY_BOT, 200, body);
}

/// Enough answers for a test whose short timeouts may also hit `GET /gateway/bot`.
fn allow_sessions(discord: &FakeDiscord, gateway: &FakeGateway) {
    for _ in 0..10 {
        allow_session(discord, gateway, 1000, 0);
    }
}

fn gateway_lookups(discord: &FakeDiscord) -> usize {
    let requests = discord.api_requests();
    requests.iter().filter(|r| r.path == GATEWAY_BOT).count()
}

/// Accepts a connection that must IDENTIFY.
async fn accept_identify(gateway: &FakeGateway, heartbeat_interval: u64) -> Connection {
    let mut connection = gateway.accept().await;
    connection.hello(heartbeat_interval).await;
    let identify = connection.receive_command().await;
    assert_eq!(identify["op"], 2, "expected IDENTIFY: {identify}");
    assert_eq!(identify["d"]["token"], "test-bot-token");
    connection
}

/// Accepts a connection that must RESUME `session_id` after `seq`.
async fn accept_resume(gateway: &FakeGateway, session_id: &str, seq: i64) -> Connection {
    let mut connection = gateway.accept().await;
    connection.hello(NO_HEARTBEAT).await;
    let resume = connection.receive_command().await;
    let expected = json!({
        "op": 6,
        "d": { "token": "test-bot-token", "session_id": session_id, "seq": seq }
    });
    assert_eq!(resume, expected);
    assert_eq!(connection.path, "/?v=10&encoding=json");
    connection
}

/// Everything up to READY of session "satu", resumable at the same gateway.
async fn first_session(discord: &FakeDiscord, gateway: &FakeGateway) -> Connection {
    allow_session(discord, gateway, 1000, 0);
    let mut connection = accept_identify(gateway, NO_HEARTBEAT).await;
    connection.ready("satu", &gateway.url()).await;
    connection
}

/// A message the bootstrap admin sent.
fn message(id: &str, content: &str) -> Value {
    json!({
        "id": id,
        "channel_id": CHANNEL,
        "author": { "id": ADMIN, "username": "ardnoan" },
        "content": content
    })
}

fn replies(discord: &FakeDiscord) -> usize {
    let path = format!("/channels/{CHANNEL}/messages");
    let requests = discord.api_requests();
    requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == path)
        .count()
}

/// Waits until the bot sent at least `count` channel messages.
async fn wait_for_replies(discord: &FakeDiscord, count: usize) {
    for _ in 0..3000 {
        if replies(discord) >= count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("expected {count} replies, got {}", replies(discord));
}

#[laravel::test]
async fn reconnect_request_resumes_without_delay(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    // Any wait but the first would hang the test.
    let mut options = quick();
    options.backoff = [Duration::ZERO, NEVER, NEVER, NEVER, NEVER, NEVER, NEVER];
    let _bot = Bot::start(&discord, options);

    let mut connection = first_session(&discord, &gateway).await;
    connection.dispatch(7, "TYPING_START", json!({})).await;
    // Only dispatches carry a sequence number that counts.
    connection.send(json!({ "op": 11, "s": 99 })).await;
    connection
        .send(json!({ "op": 7, "s": null, "d": null }))
        .await;
    // 1000 and 1001 would end the session at Discord.
    let code = connection.closed_by_bot().await;
    assert!(!matches!(code, Some(1000 | 1001)), "{code:?}");

    // RESUMED starts the waits from the beginning, so a second op 7 has no delay either.
    let mut resumed = accept_resume(&gateway, "satu", 7).await;
    resumed.dispatch(8, "RESUMED", json!({})).await;
    resumed.send(json!({ "op": 7, "d": null })).await;
    accept_resume(&gateway, "satu", 8).await;
    assert_eq!(gateway_lookups(&discord), 1, "RESUME needs no new session");
}

#[laravel::test]
async fn lost_connection_resumes(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let _bot = Bot::start(&discord, quick());

    // Cut off without a close frame.
    drop(first_session(&discord, &gateway).await);
    let mut seq = 1;
    // Closed by Discord with a code that keeps the session, 1000 and 1001 included.
    for code in [1000, 1001, 4000, 4008] {
        let mut connection = accept_resume(&gateway, "satu", seq).await;
        seq += 1;
        connection.dispatch(seq, "RESUMED", json!({})).await;
        connection.close(code).await;
    }
    accept_resume(&gateway, "satu", seq).await;
}

#[laravel::test]
async fn unanswered_heartbeat_closes_and_resumes(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let _bot = Bot::start(&discord, quick());

    allow_session(&discord, &gateway, 1000, 0);
    let mut connection = accept_identify(&gateway, 500).await;
    connection.ready("satu", &gateway.url()).await;
    let code = connection.closed_by_bot().await.expect("a close code");
    assert!(!matches!(code, 1000 | 1001), "{code} would end the session");
    accept_resume(&gateway, "satu", 1).await;
}

#[laravel::test]
async fn answered_heartbeats_keep_the_connection(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let _bot = Bot::start(&discord, quick());

    allow_session(&discord, &gateway, 1000, 0);
    let mut connection = accept_identify(&gateway, 2000).await;
    connection.ready("satu", &gateway.url()).await;
    for _ in 0..3 {
        let beat = connection.receive().await;
        assert_eq!(beat["op"], 1, "{beat}");
        connection.send(json!({ "op": 11 })).await;
    }
    // Asked for a heartbeat, the bot answers at once with the last sequence number.
    connection.dispatch(5, "TYPING_START", json!({})).await;
    connection.send(json!({ "op": 1, "d": null })).await;
    assert_eq!(connection.receive().await, json!({ "op": 1, "d": 5 }));
}

#[laravel::test]
async fn replayed_message_is_handled_once(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let _bot = Bot::start(&discord, quick());

    drop(first_session(&discord, &gateway).await);
    // Sent while the bot was away: Discord replays it, then says RESUMED.
    let mut connection = accept_resume(&gateway, "satu", 1).await;
    connection
        .dispatch(2, "MESSAGE_CREATE", message("31", "!help"))
        .await;
    connection.dispatch(3, "RESUMED", json!({})).await;
    wait_for_replies(&discord, 1).await;

    // The next RESUME asks only for what came after it.
    drop(connection);
    let mut connection = accept_resume(&gateway, "satu", 3).await;
    connection.dispatch(4, "RESUMED", json!({})).await;
    connection
        .dispatch(5, "MESSAGE_CREATE", message("32", "!help"))
        .await;
    wait_for_replies(&discord, 2).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(replies(&discord), 2, "one reply per message");
    Ok(())
}

#[laravel::test]
async fn resumable_invalid_session_resumes_again(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let _bot = Bot::start(&discord, quick());

    drop(first_session(&discord, &gateway).await);
    let mut connection = accept_resume(&gateway, "satu", 1).await;
    connection.send(json!({ "op": 9, "d": true })).await;
    accept_resume(&gateway, "satu", 1).await;
}

#[laravel::test]
async fn lost_session_identifies_again(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let _bot = Bot::start(&discord, quick());

    drop(first_session(&discord, &gateway).await);
    let mut connection = accept_resume(&gateway, "satu", 1).await;
    allow_session(&discord, &gateway, 999, 0);
    connection.send(json!({ "op": 9, "d": false })).await;

    // The new session starts from scratch, sequence number included.
    let mut connection = accept_identify(&gateway, NO_HEARTBEAT).await;
    connection.send(json!({ "op": 1, "d": null })).await;
    assert_eq!(connection.receive().await, json!({ "op": 1, "d": null }));
    connection.ready("dua", &gateway.url()).await;
    drop(connection);
    accept_resume(&gateway, "dua", 1).await;
}

/// A session Discord neither resumes nor calls invalid must not keep the bot offline forever,
/// however its connections end.
#[laravel::test]
async fn session_never_resumed_is_replaced(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let _bot = Bot::start(&discord, quick());

    drop(first_session(&discord, &gateway).await);
    allow_session(&discord, &gateway, 999, 0);
    for ending in ["cut", "op 7", "close 1000", "op 9", "cut"] {
        let mut connection = accept_resume(&gateway, "satu", 1).await;
        match ending {
            "op 7" => connection.send(json!({ "op": 7, "d": null })).await,
            "close 1000" => connection.close(1000).await,
            "op 9" => connection.send(json!({ "op": 9, "d": true })).await,
            _ => {}
        }
    }
    accept_identify(&gateway, NO_HEARTBEAT).await;
    assert_eq!(gateway_lookups(&discord), 2);
}

#[laravel::test]
async fn session_without_any_connection_is_replaced(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let _bot = Bot::start(&discord, quick());

    drop(first_session(&discord, &gateway).await);
    allow_session(&discord, &gateway, 999, 0);
    for _ in 0..8 {
        gateway.refuse().await;
    }
    accept_identify(&gateway, NO_HEARTBEAT).await;
    assert_eq!(gateway_lookups(&discord), 2);
}

#[laravel::test]
async fn unanswered_identify_and_resume_reconnect(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let mut options = quick();
    options.answer_timeout = Duration::from_secs(2);
    let _bot = Bot::start(&discord, options);
    allow_sessions(&discord, &gateway);

    // The connection is fine, but READY never comes.
    let mut silent = accept_identify(&gateway, NO_HEARTBEAT).await;
    let code = silent.closed_by_bot().await;
    assert!(!matches!(code, Some(1000 | 1001)), "{code:?}");

    let mut connection = accept_identify(&gateway, NO_HEARTBEAT).await;
    connection.ready("satu", &gateway.url()).await;
    // Once answered, silence is normal.
    connection.stays_quiet(Duration::from_millis(2500)).await;
    drop(connection);

    // Neither does RESUMED.
    let mut silent = accept_resume(&gateway, "satu", 1).await;
    let code = silent.closed_by_bot().await;
    assert!(!matches!(code, Some(1000 | 1001)), "{code:?}");
    accept_resume(&gateway, "satu", 1).await;
}

/// READY or RESUMED alone does not make a connection healthy.
#[laravel::test]
async fn short_lived_connections_wait_longer_each_time(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let mut options = quick();
    let steps = [0, 300, 600].map(Duration::from_millis);
    options.backoff = [steps[0], steps[1], steps[2], NEVER, NEVER, NEVER, NEVER];
    options.stable_after = NEVER;
    let _bot = Bot::start(&discord, options);

    drop(first_session(&discord, &gateway).await);
    for (seq, step) in (1..).zip(steps) {
        let cut = Instant::now();
        let mut connection = accept_resume(&gateway, "satu", seq).await;
        assert!(cut.elapsed() >= step, "{:?} < {step:?}", cut.elapsed());
        connection.dispatch(seq + 1, "RESUMED", json!({})).await;
    }
    assert!(!gateway.connected_within(Duration::from_millis(700)).await);
    assert_eq!(gateway_lookups(&discord), 1, "no new session was used up");
}

#[laravel::test]
async fn fatal_close_codes_stop_the_loop(_app: Application) {
    for (code, advice) in [
        (4004, "DISCORD_BOT_TOKEN"),
        (4014, "Message Content Intent"),
    ] {
        let discord = FakeDiscord::start();
        let gateway = FakeGateway::start().await;
        let mut bot = Bot::start(&discord, quick());

        allow_session(&discord, &gateway, 1000, 0);
        let mut connection = accept_identify(&gateway, NO_HEARTBEAT).await;
        connection.close(code).await;

        let error = bot.stopped().await;
        assert!(error.contains(advice), "{error}");
        assert!(!gateway.connected_within(Duration::from_millis(200)).await);
        assert_eq!(gateway_lookups(&discord), 1);
    }
}

#[laravel::test]
async fn rejected_token_stops_the_loop(_app: Application) {
    let discord = FakeDiscord::start();
    discord.reply_next(
        "GET",
        GATEWAY_BOT,
        401,
        r#"{"message":"401: Unauthorized"}"#,
    );
    let mut bot = Bot::start(&discord, quick());

    let error = bot.stopped().await;
    assert!(error.contains("DISCORD_BOT_TOKEN"), "{error}");
    assert_eq!(gateway_lookups(&discord), 1);
}

/// In `serve` nobody restarts the bot, so it must come back once the owner fixed the cause.
#[laravel::test]
async fn fatal_causes_are_retried_slowly_until_fixed(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let slow = Duration::from_millis(400);
    let mut options = quick();
    options.on_fatal = OnFatal::RetryEvery(slow);
    for _ in 0..2 {
        discord.reply_next(
            "GET",
            GATEWAY_BOT,
            401,
            r#"{"message":"401: Unauthorized"}"#,
        );
    }
    for _ in 0..3 {
        allow_session(&discord, &gateway, 1000, 0);
    }
    let started = Instant::now();
    let _bot = Bot::start(&discord, options);

    // The token works now, the intent does not yet.
    let mut connection = accept_identify(&gateway, NO_HEARTBEAT).await;
    assert!(started.elapsed() >= slow * 2);
    let closed = Instant::now();
    connection.close(4014).await;
    let mut connection = accept_identify(&gateway, NO_HEARTBEAT).await;
    assert!(closed.elapsed() >= slow);
    connection.ready("satu", &gateway.url()).await;
    // A session refused for a fatal cause is not resumed.
    connection.close(4004).await;
    accept_identify(&gateway, NO_HEARTBEAT).await;
    assert_eq!(gateway_lookups(&discord), 5);
}

/// The token goes to whatever host the bot connects to.
#[laravel::test]
async fn foreign_resume_url_is_refused(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let foreign = FakeGateway::start().await;
    let mut options = quick();
    options.any_resume_url = false;
    let _bot = Bot::start(&discord, options);

    allow_session(&discord, &gateway, 1000, 0);
    let mut connection = accept_identify(&gateway, NO_HEARTBEAT).await;
    connection.ready("satu", &foreign.url()).await;
    drop(connection);

    // The session itself is fine: it is resumed at the normal address.
    accept_resume(&gateway, "satu", 1).await;
    assert!(!foreign.connected_within(Duration::from_millis(200)).await);
}

#[laravel::test]
async fn unreachable_resume_url_falls_back_to_the_gateway(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let gone = FakeGateway::start().await.url();
    let mut options = quick();
    // Windows takes seconds to report a closed port.
    options.io_timeout = Duration::from_secs(2);
    let _bot = Bot::start(&discord, options);

    allow_sessions(&discord, &gateway);
    let mut connection = accept_identify(&gateway, NO_HEARTBEAT).await;
    connection.ready("satu", &gone).await;
    drop(connection);
    accept_resume(&gateway, "satu", 1).await;
}

#[laravel::test]
async fn silent_gateway_is_abandoned(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let mut options = quick();
    options.io_timeout = Duration::from_secs(1);
    let _bot = Bot::start(&discord, options);

    allow_sessions(&discord, &gateway);
    // Connected, but HELLO never comes.
    let _silent = gateway.accept().await;
    accept_identify(&gateway, NO_HEARTBEAT).await;
}

#[laravel::test]
async fn low_session_limit_waits_for_the_reset(_app: Application) {
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    allow_session(&discord, &gateway, 5, 700);
    allow_session(&discord, &gateway, 1000, 0);
    let started = Instant::now();
    let _bot = Bot::start(&discord, quick());

    accept_identify(&gateway, NO_HEARTBEAT).await;
    assert!(started.elapsed() >= Duration::from_millis(700));
    assert_eq!(
        gateway_lookups(&discord),
        2,
        "the limit is checked again after the wait"
    );
}

/// Replayed messages arrive all at once, but an answer still belongs to the field it was typed for.
#[laravel::test]
async fn replayed_answers_fill_the_fields_in_order(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let answers = ["first", "second", "third", "fourth"];
    let fields: Vec<Value> = answers
        .iter()
        .map(|answer| json!({ "key": format!("{answer}_key"), "label": answer, "required": true }))
        .collect();
    let schema = json!({
        "fields": fields,
        "photo_sections": [{ "key": "foto", "label": "Foto", "min_photos": 1 }]
    });
    let now = laravel::now();
    let doc_type: i64 = db::table("doc_types")
        .insert_get_id(
            values! {
                slug: "uat",
                name: "UAT",
                description: "",
                output_format: "pdf",
                input_mode: "guided",
                schema_json: schema.to_string(),
                is_active: true,
                family: "uat",
                version: 1,
                created_at: now.clone(),
                updated_at: now.clone(),
            },
            "id",
        )
        .await?;
    let draft: i64 = db::table("doc_sessions")
        .insert_get_id(
            values! {
                discord_user_id: ADMIN,
                doc_type_id: doc_type,
                status: "collecting_fields",
                current_step_key: "first_key",
                fields_data: "{}",
                created_at: now.clone(),
                updated_at: now,
            },
            "id",
        )
        .await?;
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let _bot = Bot::start(&discord, quick());

    drop(first_session(&discord, &gateway).await);
    let mut connection = accept_resume(&gateway, "satu", 1).await;
    for (seq, answer) in (2..).zip(answers) {
        let id = format!("4{seq}");
        connection
            .dispatch(seq, "MESSAGE_CREATE", message(&id, answer))
            .await;
    }
    wait_for_replies(&discord, answers.len()).await;

    let stored: Option<String> = db::table("doc_sessions")
        .filter(col("id").eq(draft))
        .value("fields_data")
        .await?;
    let stored: Value = serde_json::from_str(&stored.expect("the draft")).unwrap();
    let expected = json!({
        "first_key": "first", "second_key": "second", "third_key": "third", "fourth_key": "fourth"
    });
    assert_eq!(stored, expected);
    Ok(())
}

#[laravel::test]
async fn replayed_photos_are_in_the_document(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    catalog::start_session(ADMIN, 1, None).await?;
    let discord = FakeDiscord::start();
    let gateway = FakeGateway::start().await;
    let _bot = Bot::start(&discord, quick());

    drop(first_session(&discord, &gateway).await);
    let mut connection = accept_resume(&gateway, "satu", 1).await;
    for (seq, id, photos) in [(2, "41", ["1", "2", "3"]), (3, "42", ["4", "5", "6"])] {
        let mut album = message(id, "");
        album["attachments"] = photos
            .map(|photo| {
                json!({
                    "id": photo, "filename": "1.jpg", "content_type": "image/jpeg",
                    "url": discord.photo_url()
                })
            })
            .into_iter()
            .collect();
        connection.dispatch(seq, "MESSAGE_CREATE", album).await;
    }
    connection
        .dispatch(4, "MESSAGE_CREATE", message("43", "!create_doc"))
        .await;
    // One reply per photo message, "Sedang memproses", then the document or the reason there is none.
    wait_for_replies(&discord, 4).await;

    let requests = discord.api_requests();
    let files = requests.iter().filter(|r| r.file().is_some()).count();
    assert_eq!(files, 1, "the document was sent");
    let photos: Vec<String> = db::table("session_photos")
        .order_by(col("sort_order").asc())
        .pluck("attachment_id")
        .await?;
    assert_eq!(photos, ["1", "2", "3", "4", "5", "6"]);
    let in_document: Option<i32> = db::table("generation_logs").value("photo_count").await?;
    assert_eq!(in_document, Some(6));
    Ok(())
}
