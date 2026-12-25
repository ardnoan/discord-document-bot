//! Bot Telegram terhadap server Telegram tiruan: alur dokumen, whitelist, polling, dan admin.

use std::time::Duration;

use app::config::services::BotSettings;
use app::services::seeder;
use app::services::telegram::TelegramClient;
use app::services::telegram_bot::{self, PollOptions, plan, poll_forever};
use laravel::db::{self, col, values};
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

#[path = "support/fake_telegram.rs"]
mod fake_telegram;

use fake_telegram::{Call, FakeTelegram, TOKEN};

const BUDI: i64 = 700100200;
/// Discord ID of the bootstrap admin in the test settings.
const DISCORD_ADMIN: &str = "809545341077946398";

fn settings() -> BotSettings {
    laravel::config().section::<BotSettings>().clone()
}

fn client(telegram: &FakeTelegram) -> TelegramClient {
    TelegramClient::with_api_base(TOKEN, &telegram.base())
}

async fn allow(key: &str, name: &str) -> laravel::Result<()> {
    let now = laravel::now();
    db::table("discord_users")
        .insert(values! {
            discord_user_id: key,
            username: Option::<String>::None,
            full_name: name,
            role: "user",
            is_allowed: true,
            created_at: now.clone(),
            updated_at: now,
        })
        .await?;
    Ok(())
}

/// Seeded data, Budi's Telegram account on the whitelist, and a fake Telegram.
async fn ready() -> laravel::Result<FakeTelegram> {
    seeder::ensure_seeded().await?;
    allow(&format!("tg:{BUDI}"), "Budi Santoso").await?;
    Ok(FakeTelegram::start())
}

fn from(user: i64) -> Value {
    json!({ "id": user, "is_bot": false, "first_name": "Budi", "username": "budi" })
}

fn message(user: i64, extra: Value) -> Value {
    let mut message = json!({
        "message_id": 10,
        "from": from(user),
        "chat": { "id": user, "type": "private" },
    });
    for (key, value) in extra.as_object().unwrap() {
        message[key] = value.clone();
    }
    json!({ "update_id": 1, "message": message })
}

fn text(text: &str) -> Value {
    message(BUDI, json!({ "text": text }))
}

fn photo(file_id: &str) -> Value {
    message(
        BUDI,
        json!({ "photo": [
            { "file_id": "kecil", "width": 90, "height": 60 },
            { "file_id": file_id, "width": 1280, "height": 800 },
            { "file_id": "sedang", "width": 320, "height": 200 },
        ]}),
    )
}

fn press(data: &str) -> Value {
    json!({ "update_id": 1, "callback_query": {
        "id": "cb1",
        "from": from(BUDI),
        "message": { "message_id": 77, "chat": { "id": BUDI, "type": "private" } },
        "data": data,
    }})
}

/// Handles updates that arrive together, and returns the calls that caused.
async fn send(telegram: &FakeTelegram, updates: Vec<Value>) -> laravel::Result<Vec<Call>> {
    let client = client(telegram);
    for work in plan(updates) {
        telegram_bot::handle(&client, &settings(), work).await?;
    }
    let mut calls = telegram.take();
    // Sent at the same time as the next step, so it can arrive before or after that.
    calls.sort_by_key(|call| call.method != "answerCallbackQuery");
    Ok(calls)
}

fn methods(calls: &[Call]) -> Vec<&str> {
    calls.iter().map(|call| call.method.as_str()).collect()
}

/// The `/start` choice whose label contains `label`.
async fn choice(telegram: &FakeTelegram, label: &str) -> laravel::Result<String> {
    let calls = send(telegram, vec![text("/start")]).await?;
    let rows = calls[0].params["reply_markup"]["inline_keyboard"].clone();
    let button = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| &row[0])
        .find(|button| button["text"].as_str().unwrap().contains(label))
        .unwrap_or_else(|| panic!("{label} not in {rows}"));
    Ok(button["callback_data"].as_str().unwrap().into())
}

async fn photo_rows() -> laravel::Result<Vec<(String, Option<String>)>> {
    #[derive(db::FromRow)]
    struct Row {
        attachment_url: String,
        caption: Option<String>,
    }
    let rows: Vec<Row> = db::table("session_photos")
        .select(["attachment_url", "caption"])
        .order_by(col("sort_order").asc())
        .get()
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.attachment_url, r.caption))
        .collect())
}

async fn draft_status() -> laravel::Result<String> {
    let status: Option<String> = db::table("doc_sessions")
        .order_by(col("id").desc())
        .value("status")
        .await?;
    Ok(status.unwrap_or_default())
}

#[laravel::test]
async fn a_document_is_made_from_start_to_finish(_app: Application) -> laravel::Result<()> {
    let telegram = ready().await?;

    let d2p = choice(&telegram, "Foto saja").await?;
    let calls = send(&telegram, vec![press(&d2p)]).await?;
    // The menu itself becomes the next step, so it can't be used twice.
    assert_eq!(methods(&calls), ["answerCallbackQuery", "editMessageText"]);
    assert_eq!(calls[1].params["message_id"], 77);
    assert!(
        calls[1].text().contains("Kirim foto"),
        "{}",
        calls[1].text()
    );
    assert!(!calls[1].text().contains("/upload"), "{}", calls[1].text());

    // An album arrives as one message per photo, and gets one answer.
    let mut second = photo("FOTO-2");
    second["message"]["caption"] = json!("Rak <server> & kabel");
    let calls = send(&telegram, vec![photo("FOTO-1"), second]).await?;
    assert_eq!(methods(&calls), ["sendMessage"]);
    assert!(
        calls[0].text().contains("2 foto tersimpan"),
        "{}",
        calls[0].text()
    );
    let [create, cancel] = calls[0].buttons()[..] else {
        panic!("{:?}", calls[0].buttons());
    };
    assert!(create.starts_with("create_doc#") && cancel.starts_with("cancel_doc#"));
    let create = create.to_string();
    assert_eq!(
        photo_rows().await?,
        [
            ("FOTO-1".to_string(), None),
            (
                "FOTO-2".to_string(),
                Some("Rak <server> & kabel".to_string())
            ),
        ]
    );

    let calls = send(&telegram, vec![press(&create)]).await?;
    assert_eq!(
        methods(&calls),
        [
            "answerCallbackQuery",
            "editMessageText",
            "getFile",
            "getFile",
            "sendDocument",
            "editMessageText"
        ]
    );
    let sent = &calls[4];
    assert!(sent.file.starts_with(b"%PDF"));
    assert_eq!(sent.params["chat_id"], BUDI.to_string());
    assert!(sent.params["file_name"].as_str().unwrap().ends_with(".pdf"));
    assert!(
        calls[5].text().contains("Dokumen selesai"),
        "{}",
        calls[5].text()
    );
    assert!(calls[5].buttons().is_empty());
    assert_eq!(draft_status().await?, "completed");

    // Pressing it again does nothing but tell why, and takes the button away.
    let calls = send(&telegram, vec![press(&create)]).await?;
    assert_eq!(
        methods(&calls),
        ["answerCallbackQuery", "editMessageReplyMarkup"]
    );
    assert_eq!(calls[0].params["show_alert"], true);
    Ok(())
}

#[laravel::test]
async fn fields_are_answered_by_typing(_app: Application) -> laravel::Result<()> {
    let telegram = ready().await?;
    let long_key = "k".repeat(60);
    let schema = json!({
        "fields": [
            { "key": "project", "label": "Nama Project", "required": true },
            { "key": long_key, "label": "Catatan", "required": false },
            { "key": "lokasi", "label": "Lokasi", "required": false }
        ],
        "photo_sections": [{ "key": "bukti", "label": "Bukti", "min_photos": 0 }]
    });
    let now = laravel::now();
    db::table("doc_types")
        .insert(values! {
            slug: "uat",
            name: "UAT",
            output_format: "pdf",
            input_mode: "guided",
            schema_json: schema.to_string(),
            is_active: true,
            created_at: now.clone(),
            updated_at: now,
        })
        .await?;

    let calls = send(&telegram, vec![press("start_doc:uat")]).await?;
    let first = calls.last().unwrap();
    assert!(first.text().contains("Nama Project"), "{}", first.text());
    assert!(
        first.text().contains("Ketik jawabannya"),
        "{}",
        first.text()
    );
    // Telegram has no forms, so there is no button for one.
    assert!(!first.buttons().iter().any(|b| b.starts_with("open_field")));

    let calls = send(&telegram, vec![text("/skip")]).await?;
    assert!(
        calls[0].text().contains("wajib diisi"),
        "{}",
        calls[0].text()
    );
    let calls = send(&telegram, vec![text("IBSS <2026> & co")]).await?;
    assert!(calls[0].text().contains("Catatan"), "{}", calls[0].text());
    // The long field key doesn't fit in a Telegram button.
    assert!(
        calls[0]
            .buttons()
            .iter()
            .any(|b| b.starts_with("skip_field#")),
        "{:?}",
        calls[0].buttons()
    );
    let calls = send(&telegram, vec![press("skip_field")]).await?;
    assert!(calls[1].text().contains("Lokasi"), "{}", calls[1].text());
    assert!(calls[1].buttons()[0].starts_with("skip_field:lokasi#"));
    let calls = send(&telegram, vec![text("/skip")]).await?;
    assert!(calls[0].text().contains("Bukti"), "{}", calls[0].text());

    // What the user typed can't break the formatting.
    let calls = send(&telegram, vec![text("/status")]).await?;
    assert!(
        calls[0].text().contains("IBSS &lt;2026&gt; &amp; co"),
        "{}",
        calls[0].text()
    );
    // A button of an earlier step only explains itself.
    let calls = send(&telegram, vec![press("skip_field:lokasi")]).await?;
    assert_eq!(
        methods(&calls),
        ["answerCallbackQuery", "editMessageReplyMarkup"]
    );

    let calls = send(&telegram, vec![text("halo")]).await?;
    assert!(
        calls[0].text().contains("Kirim foto"),
        "{}",
        calls[0].text()
    );
    send(&telegram, vec![text("/cancel")]).await?;
    assert_eq!(draft_status().await?, "cancelled");
    let calls = send(&telegram, vec![text("halo")]).await?;
    assert!(
        calls[0].text().contains("Belum ada draft"),
        "{}",
        calls[0].text()
    );
    Ok(())
}

#[laravel::test]
async fn a_failed_upload_can_be_tried_again(_app: Application) -> laravel::Result<()> {
    let telegram = ready().await?;
    let d2p = choice(&telegram, "Foto saja").await?;
    send(&telegram, vec![press(&d2p)]).await?;
    send(&telegram, vec![photo("FOTO-1")]).await?;

    telegram.fail_next("sendDocument", 400, "Bad Request: file is too big");
    let calls = send(&telegram, vec![text("/create_doc")]).await?;
    let last = calls.last().unwrap();
    assert_eq!(last.method, "editMessageText");
    assert!(last.text().contains("file is too big"), "{}", last.text());
    let retry = last.buttons()[0].to_string();
    assert!(retry.starts_with("create_doc:"), "{retry}");
    assert_eq!(draft_status().await?, "collecting_photos");
    let status: Option<String> = db::table("generation_logs")
        .order_by(col("id").desc())
        .value("status")
        .await?;
    assert_eq!(status.as_deref(), Some("error"));

    let calls = send(&telegram, vec![press(&retry)]).await?;
    assert!(calls.last().unwrap().text().contains("Dokumen selesai"));
    assert_eq!(draft_status().await?, "completed");

    // A document that is too large fails every time, so there is no button to try again.
    let d2p = choice(&telegram, "Foto saja").await?;
    send(&telegram, vec![press(&d2p)]).await?;
    send(&telegram, vec![photo("FOTO-1")]).await?;
    telegram.fail_next("sendDocument", 413, "Request Entity Too Large");
    let calls = send(&telegram, vec![text("/create_doc")]).await?;
    let last = calls.last().unwrap();
    assert!(last.text().contains("terlalu besar untuk Telegram"), "{}", last.text());
    assert!(last.text().contains("tetap tersimpan"), "{}", last.text());
    assert!(last.buttons().is_empty());
    assert_eq!(draft_status().await?, "collecting_photos");
    send(&telegram, vec![text("/cancel")]).await?;

    // The draft must not stay locked when even the "please wait" message can't be sent.
    let d2p = choice(&telegram, "Foto saja").await?;
    send(&telegram, vec![press(&d2p)]).await?;
    send(&telegram, vec![photo("FOTO-1")]).await?;
    telegram.fail_next("sendMessage", 403, "Forbidden: bot was blocked by the user");
    assert!(send(&telegram, vec![text("/create_doc")]).await.is_err());
    assert_eq!(draft_status().await?, "collecting_photos");
    Ok(())
}

#[laravel::test]
async fn unusable_files_are_named_not_saved(_app: Application) -> laravel::Result<()> {
    let telegram = ready().await?;
    let d2p = choice(&telegram, "Foto saja").await?;
    send(&telegram, vec![press(&d2p)]).await?;
    let file = |id: &str, mime: &str, size: u64| {
        message(
            BUDI,
            json!({ "document": { "file_id": id, "mime_type": mime, "file_size": size } }),
        )
    };

    let calls = send(
        &telegram,
        vec![
            file("TAJAM", "image/png", 5_000_000),
            file("HP", "image/heic", 5_000_000),
        ],
    )
    .await?;
    // A file without a thumbnail is looked at before it is saved.
    assert_eq!(methods(&calls), ["getFile", "sendMessage"]);
    assert!(calls[1].text().contains("1 foto tersimpan"), "{}", calls[1].text());
    assert!(calls[1].text().contains("1 file dilewati"), "{}", calls[1].text());

    let calls = send(&telegram, vec![file("BESAR", "image/png", 25_000_000)]).await?;
    assert!(
        calls[0].text().contains("lebih besar dari 20 MB"),
        "{}",
        calls[0].text()
    );
    assert_eq!(photo_rows().await?, [("TAJAM".to_string(), None)]);

    // Text that only calls itself a photo.
    telegram.serve_file(b"ini catatan, bukan foto, walau namanya berakhiran jpg");
    let named = |thumbnail: Value| {
        message(
            BUDI,
            json!({ "document": {
                "file_id": "PALSU", "file_name": "catatan.jpg", "mime_type": "image/jpeg",
                "file_size": 53, "thumbnail": thumbnail,
            } }),
        )
    };
    let calls = send(&telegram, vec![named(Value::Null)]).await?;
    let told = calls.last().unwrap().text();
    assert!(told.contains("1 file dilewati") && told.contains("catatan.jpg"), "{told}");
    assert!(!told.contains("tersimpan"), "{told}");
    assert_eq!(photo_rows().await?.len(), 1);

    // Telegram made a thumbnail, or can't be asked right now: no reason to refuse the photo.
    let calls = send(&telegram, vec![named(json!({ "file_id": "kecil" }))]).await?;
    assert_eq!(methods(&calls), ["sendMessage"]);
    telegram.fail_next("getFile", 500, "Internal Server Error");
    send(&telegram, vec![named(Value::Null)]).await?;
    assert_eq!(photo_rows().await?.len(), 3);
    Ok(())
}

#[laravel::test]
async fn only_whitelisted_telegram_accounts_get_in(_app: Application) -> laravel::Result<()> {
    let telegram = ready().await?;
    let mut open = settings();
    open.open_access = true;
    let client = client(&telegram);
    let deliver = async |update: Value| -> laravel::Result<Vec<Call>> {
        for work in plan(vec![update]) {
            telegram_bot::handle(&client, &open, work).await?;
        }
        Ok(telegram.take())
    };

    // The Discord admin's number on Telegram is someone else, and open access is for Discord.
    let stranger: i64 = DISCORD_ADMIN.parse().unwrap();
    let calls = deliver(message(stranger, json!({ "text": "/start" }))).await?;
    assert_eq!(methods(&calls), ["sendMessage"]);
    assert!(
        calls[0]
            .text()
            .contains(&format!("<code>{stranger}</code>")),
        "{}",
        calls[0].text()
    );
    assert!(calls[0].buttons().is_empty());

    let mut pressed = press("start_doc:d2p");
    pressed["callback_query"]["from"]["id"] = json!(stranger);
    assert_eq!(methods(&deliver(pressed).await?), ["answerCallbackQuery"]);
    assert_eq!(db::table("doc_sessions").count().await?, 0);

    // In groups the bot stays quiet, except to say where it works.
    let group = |text: &str| {
        let mut update = message(BUDI, json!({ "text": text }));
        update["message"]["chat"] = json!({ "id": -100, "type": "supergroup" });
        update
    };
    assert!(deliver(group("halo semua")).await?.is_empty());
    let calls = deliver(group("/start@docbot_uji_bot")).await?;
    assert!(
        calls[0].text().contains("chat pribadi"),
        "{}",
        calls[0].text()
    );
    Ok(())
}

/// The running polling loop; stops when dropped.
struct Bot(JoinHandle<()>);

impl Bot {
    fn start(client: TelegramClient, retry: Duration) -> Self {
        Self::start_waiting(client, retry, Duration::ZERO)
    }

    fn start_waiting(client: TelegramClient, retry: Duration, poll: Duration) -> Self {
        let options = PollOptions {
            poll,
            backoff: [retry; 5],
            rejected: retry,
            conflict: retry,
        };
        let settings = settings();
        Self(laravel::task::spawn(poll_forever(
            client, settings, options,
        )))
    }
}

impl Drop for Bot {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[laravel::test]
async fn polling_survives_errors_and_handles_each_update_once(
    _app: Application,
) -> laravel::Result<()> {
    let telegram = ready().await?;
    telegram.fail_next("getMe", 401, "Unauthorized");
    telegram.fail_next(
        "getUpdates",
        409,
        "Conflict: terminated by other getUpdates request",
    );
    telegram.reply_next("getUpdates", json!("<html>502</html>"));
    telegram.reply_next(
        "sendMessage",
        json!({ "ok": false, "error_code": 429, "description": "Too Many Requests",
            "parameters": { "retry_after": 0 } }),
    );
    telegram.push(text("/help"));
    // An update of a kind this bot can't read must not block the ones after it.
    telegram.push(json!({ "message": { "aneh": true } }));
    telegram.push(text("/status"));
    let bot = Bot::start(client(&telegram), Duration::from_millis(5));

    let answers = |calls: &[Call]| calls.iter().filter(|c| c.method == "sendMessage").count();
    // The first one twice, because Telegram asked to wait.
    telegram
        .wait_for("three sends", |calls| answers(calls) >= 3)
        .await;
    let confirmed = |calls: &[Call]| calls.iter().any(|c| c.params["offset"] == 1003);
    telegram.wait_for("confirmation", confirmed).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let calls = telegram.calls();
    assert_eq!(answers(&calls), 3);
    let texts: Vec<&str> = calls
        .iter()
        .map(Call::text)
        .filter(|t| !t.is_empty())
        .collect();
    assert!(
        texts[0].contains("Panduan") && texts[1] == texts[0],
        "{texts:?}"
    );
    assert!(texts[2].contains("Tidak ada draft aktif"), "{texts:?}");
    assert!(calls.iter().any(|c| c.method == "deleteWebhook"));
    drop(bot);
    Ok(())
}

#[laravel::test]
async fn after_a_lost_connection_the_first_try_does_not_wait(
    _app: Application,
) -> laravel::Result<()> {
    let telegram = ready().await?;
    telegram.reply_next("getUpdates", json!("<html>502</html>"));
    let poll = Duration::from_secs(10);
    let _bot = Bot::start_waiting(client(&telegram), Duration::from_millis(5), poll);

    let waits = |calls: &[Call]| -> Vec<i64> {
        let polls = calls.iter().filter(|c| c.method == "getUpdates");
        polls.filter_map(|c| c.params["timeout"].as_i64()).collect()
    };
    telegram
        .wait_for("three polls", |calls| waits(calls).len() >= 3)
        .await;
    assert_eq!(waits(&telegram.calls())[..3], [10, 0, 10]);
    Ok(())
}

#[tokio::test]
async fn a_dead_connection_is_given_up_soon() {
    // Accepts the connection but never answers, like a line that died unnoticed.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", silent.local_addr().unwrap());
    let client = TelegramClient::with_api_base(TOKEN, &base);
    let updates = client.updates(None, Duration::ZERO);
    let given_up = tokio::time::timeout(Duration::from_secs(10), updates).await;
    assert!(given_up.expect("still waiting after 10 seconds").is_err());
}

#[tokio::test]
async fn a_wrong_token_is_reported_without_showing_it() {
    let telegram = FakeTelegram::start();
    let wrong = TelegramClient::with_api_base("999:SALAH", &telegram.base());
    let error = wrong.prepare().await.unwrap_err().to_string();
    assert!(error.contains("TELEGRAM_BOT_TOKEN ditolak"), "{error}");
    assert!(!error.contains("SALAH"), "{error}");
}

fn admin() -> Value {
    json!({ "admin_authed": true })
}

fn flash(resp: &TestResponse, key: &str) -> String {
    let value = resp.session(key).and_then(Value::as_str);
    value.unwrap_or_default().into()
}

#[laravel::test]
async fn admin_keeps_the_platforms_apart(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let add = async |fields: &[(&str, &str)]| {
        app.post("/admin/users")
            .with_session(admin())
            .form(fields)
            .await
    };
    for platform in ["discord", "telegram"] {
        let resp = add(&[
            ("platform", platform),
            ("user_id", " 700100200 "),
            ("full_name", platform),
            ("role", "user"),
        ])
        .await;
        assert!(!flash(&resp, "flash_ok").is_empty(), "{platform}");
    }
    for (platform, id) in [
        ("telegram", "@budi"),
        ("telegram", "tg:1"),
        ("whatsapp", "1"),
    ] {
        let resp = add(&[("platform", platform), ("user_id", id), ("role", "user")]).await;
        assert!(!flash(&resp, "flash_error").is_empty(), "{platform} {id}");
    }
    let keys: Vec<String> = db::table("discord_users")
        .order_by(col("id").asc())
        .pluck("discord_user_id")
        .await?;
    assert_eq!(keys, [DISCORD_ADMIN, "700100200", "tg:700100200"]);

    let page = app.get("/admin/users").with_session(admin()).await;
    page.assert_ok();
    let html = page.text();
    assert!(html.contains("Telegram 700100200") && html.contains("Discord 700100200"));
    assert!(!html.contains("tg:"), "our prefix is not for people");
    Ok(())
}

#[laravel::test]
async fn admin_downloads_a_telegram_document_through_the_server(
    app: Application,
) -> laravel::Result<()> {
    let telegram = ready().await?;
    app.swap(client(&telegram));
    let d2p = choice(&telegram, "Foto saja").await?;
    send(&telegram, vec![press(&d2p)]).await?;
    send(&telegram, vec![photo("FOTO-1")]).await?;
    send(&telegram, vec![press("create_doc")]).await?;
    let id: Option<i64> = db::table("generation_logs")
        .order_by(col("id").desc())
        .value("id")
        .await?;
    let path = format!("/admin/logs/{}/download", id.unwrap());

    let logs = app.get("/admin/logs").with_session(admin()).await;
    assert!(logs.text().contains(&path) && logs.text().contains(&format!("Telegram {BUDI}")));

    telegram.serve_file(b"%PDF-isi dokumen");
    let resp = app.get(&path).with_session(admin()).await;
    resp.assert_ok();
    assert_eq!(resp.text(), "%PDF-isi dokumen");
    resp.assert_header("cache-control", "no-store");
    let calls = telegram.take();
    assert_eq!(calls[0].params["file_id"], "DOKUMEN-TERKIRIM");

    telegram.fail_next(
        "getFile",
        400,
        "Bad Request: file is temporarily unavailable",
    );
    let resp = app.get(&path).with_session(admin()).await;
    resp.assert_redirect_to("/admin/logs");
    let error = flash(&resp, "flash_error");
    assert!(
        error.contains("temporarily unavailable") && !error.contains(TOKEN),
        "{error}"
    );

    // Without a login there is no document.
    let resp = app.get(&path).await;
    assert_eq!(resp.status(), 302);
    resp.assert_redirect_to("/admin/login");
    Ok(())
}

async fn draft_id() -> laravel::Result<i64> {
    let id: Option<i64> = db::table("doc_sessions")
        .order_by(col("id").desc())
        .value("id")
        .await?;
    Ok(id.unwrap())
}

#[laravel::test]
async fn buttons_of_an_earlier_draft_leave_the_current_one_alone(
    _app: Application,
) -> laravel::Result<()> {
    let telegram = ready().await?;
    let d2p = choice(&telegram, "Foto saja").await?;
    send(&telegram, vec![press(&d2p)]).await?;
    let old = draft_id().await?;
    send(&telegram, vec![press(&d2p)]).await?;
    send(&telegram, vec![photo("FOTO-1")]).await?;

    for action in ["cancel_doc", "next_section", "create_doc", "skip_field"] {
        let calls = send(&telegram, vec![press(&format!("{action}#{old}"))]).await?;
        assert_eq!(
            methods(&calls),
            ["answerCallbackQuery", "editMessageReplyMarkup"],
            "{action}"
        );
        assert_eq!(calls[0].params["show_alert"], true, "{action}");
        assert_eq!(draft_status().await?, "collecting_photos", "{action}");
    }
    let current = draft_id().await?;
    send(&telegram, vec![press(&format!("cancel_doc#{current}"))]).await?;
    assert_eq!(draft_status().await?, "cancelled");
    Ok(())
}

#[laravel::test]
async fn nothing_is_dropped_without_a_word(_app: Application) -> laravel::Result<()> {
    let telegram = ready().await?;
    let d2p = choice(&telegram, "Foto saja").await?;
    send(&telegram, vec![press(&d2p)]).await?;

    // An album's caption is on one photo only; an unnamed type is judged by the file name.
    let album = |id: &str, photos: [(&str, Option<&str>); 3]| {
        photos
            .map(|(file_id, caption)| {
                let mut item = photo(file_id);
                item["message"]["media_group_id"] = json!(id);
                item["message"]["caption"] = json!(caption);
                item
            })
            .to_vec()
    };
    let one = album("1", [("A", None), ("B", Some("Ruang server")), ("C", None)]);
    send(&telegram, one).await?;
    let own = album("2", [("E", Some("Pintu")), ("F", None), ("G", Some("Rak"))]);
    send(&telegram, own).await?;
    let file = json!({ "document": { "file_id": "D", "file_name": "IMG_1.JPG" } });
    send(&telegram, vec![message(BUDI, file)]).await?;
    let caption = |text: &str| Some(text.to_string());
    assert_eq!(
        photo_rows().await?,
        [
            ("A".to_string(), caption("Ruang server")),
            ("B".to_string(), caption("Ruang server")),
            ("C".to_string(), caption("Ruang server")),
            ("E".to_string(), caption("Pintu")),
            ("F".to_string(), None),
            ("G".to_string(), caption("Rak")),
            ("D".to_string(), None),
        ]
    );

    // Above the limit of 30.
    let many = (0..28).map(|i| photo(&format!("X{i}"))).collect();
    let calls = send(&telegram, many).await?;
    let reply = calls[0].text();
    assert!(reply.contains("23 foto tersimpan"), "{reply}");
    assert!(reply.contains("5 foto lain"), "{reply}");

    let calls = send(&telegram, vec![message(BUDI, json!({ "sticker": {} }))]).await?;
    assert!(
        calls[0].text().contains("hanya menerima foto"),
        "{}",
        calls[0].text()
    );

    // While the document is being made there is a draft, just not an open one.
    let now = laravel::now();
    db::table("doc_sessions")
        .filter(col("id").eq(draft_id().await?))
        .update(values! { status: "generating", updated_at: now })
        .await?;
    for update in [text("halo"), text("/cancel"), photo("Y")] {
        let calls = send(&telegram, vec![update]).await?;
        assert!(
            calls[0].text().contains("sedang disusun"),
            "{}",
            calls[0].text()
        );
    }
    assert_eq!(draft_status().await?, "generating");

    // A failure on our side: the message is gone for Telegram, so the user is told.
    db::table("doc_sessions").delete().await?;
    send(&telegram, vec![press(&d2p)]).await?;
    db::table("doc_types")
        .update(values! { schema_json: "rusak" })
        .await?;
    let client = client(&telegram);
    for work in plan(vec![photo("Z")]) {
        assert!(
            telegram_bot::handle(&client, &settings(), work)
                .await
                .is_err()
        );
    }
    let calls = telegram.take();
    assert!(
        calls[0].text().contains("Ada gangguan"),
        "{}",
        calls[0].text()
    );
    Ok(())
}

/// Ids of the messages that lost their buttons.
fn cleared(calls: &[Call]) -> Vec<i64> {
    calls
        .iter()
        .filter(|call| call.method == "editMessageReplyMarkup")
        .map(|call| call.params["message_id"].as_i64().unwrap())
        .collect()
}

#[laravel::test]
async fn only_the_newest_message_has_buttons(_app: Application) -> laravel::Result<()> {
    let telegram = ready().await?;
    // One bot, which remembers its messages between updates.
    let client = client(&telegram);
    let deliver = async |update: Value| -> laravel::Result<Vec<Call>> {
        for work in plan(vec![update]) {
            telegram_bot::handle(&client, &settings(), work).await?;
        }
        Ok(telegram.take())
    };
    let d2p = choice(&telegram, "Foto saja").await?;

    // Chosen on message 77. The fake numbers new messages from 500, the menu above was the first.
    deliver(press(&d2p)).await?;
    assert_eq!(cleared(&deliver(photo("A")).await?), [77]);
    assert_eq!(cleared(&deliver(photo("B")).await?), [501]);
    // An answer without buttons leaves them where they are.
    assert!(cleared(&deliver(text("halo")).await?).is_empty());
    let calls = deliver(text("/create_doc")).await?;
    assert_eq!(cleared(&calls), [502]);
    assert_eq!(draft_status().await?, "completed");

    // Create Doc on an older message clears the newest one too, and so does typing /cancel.
    deliver(press(&d2p)).await?;
    deliver(photo("C")).await?;
    let newest = client.swap_newest_prompt(BUDI, None).unwrap();
    client.swap_newest_prompt(BUDI, Some(newest));
    assert_eq!(cleared(&deliver(press("create_doc")).await?), [newest]);
    deliver(press(&d2p)).await?;
    assert_eq!(cleared(&deliver(text("/cancel")).await?), [77]);
    assert!(cleared(&deliver(photo("D")).await?).is_empty());
    Ok(())
}

#[laravel::test]
async fn a_missing_photo_is_named_and_the_draft_can_be_retried(
    _app: Application,
) -> laravel::Result<()> {
    let telegram = ready().await?;
    let d2p = choice(&telegram, "Foto saja").await?;
    send(&telegram, vec![press(&d2p)]).await?;
    // More than are downloaded at the same time.
    let photos = (1..=9).map(|i| photo(&format!("F{i}"))).collect();
    send(&telegram, photos).await?;

    telegram.fail_next("getFile", 400, "Bad Request: wrong file_id");
    let calls = send(&telegram, vec![press("create_doc")]).await?;
    let last = calls
        .iter()
        .rfind(|call| call.method == "editMessageText")
        .unwrap();
    assert!(
        last.text().contains("Gagal mengunduh foto #") && last.text().contains("wrong file_id"),
        "{}",
        last.text()
    );
    assert!(!methods(&calls).contains(&"sendDocument"));
    assert_eq!(draft_status().await?, "collecting_photos");

    let calls = send(&telegram, vec![press("create_doc")]).await?;
    let sent = calls.iter().find(|call| call.method == "sendDocument");
    let caption = sent.unwrap().params["caption"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(caption.contains("9 foto"), "{caption}");
    Ok(())
}

/// The name in the file sent by the last Create Doc, after pressing `create`.
async fn sent_name(telegram: &FakeTelegram, create: &str) -> laravel::Result<(String, Vec<u8>)> {
    let calls = send(telegram, vec![press(create)]).await?;
    let sent = calls
        .iter()
        .find(|call| call.method == "sendDocument")
        .unwrap_or_else(|| panic!("{:?}", methods(&calls)));
    Ok((sent.params["file_name"].as_str().unwrap().into(), sent.file.clone()))
}

fn album(count: usize) -> Vec<Value> {
    (1..=count).map(|i| photo(&format!("CAPTURE-{i}"))).collect()
}

fn today() -> String {
    app::domain::clock::wib_timestamp(chrono::Utc::now()).date_file
}

#[laravel::test]
async fn capture_d2p_is_start_ten_photos_done(_app: Application) -> laravel::Result<()> {
    let telegram = ready().await?;
    let capture = choice(&telegram, "Capture D2P").await?;
    let calls = send(&telegram, vec![press(&capture)]).await?;
    let ask = calls.last().unwrap().text().to_string();
    assert!(ask.contains("Aplikasi / module / direktori"), "{ask}");
    assert!(ask.contains("langsung kirim fotonya"), "{ask}");

    // No answer: the photos can come right away.
    let calls = send(&telegram, album(10)).await?;
    assert_eq!(methods(&calls), ["sendMessage"], "one answer for the whole album");
    let saved = calls[0].text().to_string();
    assert!(saved.contains("10 foto tersimpan"), "{saved}");
    assert!(saved.contains("Opsional, ketik di chat"), "{saved}");
    let create = calls[0].buttons()[0].to_string();
    let (name, pdf) = sent_name(&telegram, &create).await?;
    assert_eq!(name, format!("Capture D2P {}.pdf", today()));
    assert!(pdf.starts_with(b"%PDF"));
    let photos: Option<i64> = db::table("generation_logs")
        .order_by(col("id").desc())
        .value("photo_count")
        .await?;
    assert_eq!(photos, Some(10));
    Ok(())
}

#[laravel::test]
async fn capture_d2p_takes_the_name_before_or_after_the_photos(
    _app: Application,
) -> laravel::Result<()> {
    let telegram = ready().await?;
    let expected = format!("Capture D2P {} Billing Payment src-payment.pdf", today());
    let typed = "Billing Payment src/payment";

    let capture = choice(&telegram, "Capture D2P").await?;
    send(&telegram, vec![press(&capture)]).await?;
    let calls = send(&telegram, vec![text(typed)]).await?;
    assert!(calls[0].text().contains("Kirim foto"), "{}", calls[0].text());
    let calls = send(&telegram, album(1)).await?;
    assert!(!calls[0].text().contains("Opsional"), "{}", calls[0].text());
    let create = calls[0].buttons()[0].to_string();
    assert_eq!(sent_name(&telegram, &create).await?.0, expected);

    let capture = choice(&telegram, "Capture D2P").await?;
    send(&telegram, vec![press(&capture)]).await?;
    send(&telegram, album(3)).await?;
    let calls = send(&telegram, vec![text(typed)]).await?;
    let saved = calls.iter().find(|c| c.method == "sendMessage").unwrap();
    assert!(saved.text().contains("Draft berisi <b>3</b> foto"), "{}", saved.text());
    let create = saved.buttons()[0].to_string();
    assert_eq!(sent_name(&telegram, &create).await?.0, expected);
    Ok(())
}

#[laravel::test]
async fn start_with_one_document_skips_the_menu(_app: Application) -> laravel::Result<()> {
    let telegram = ready().await?;
    db::table("doc_types")
        .filter(col("slug").ne("d2p-v3"))
        .update(values! { is_active: false })
        .await?;
    let calls = send(&telegram, vec![text("/start")]).await?;
    assert_eq!(methods(&calls), ["sendMessage"]);
    assert!(calls[0].text().contains("Capture D2P v3"), "{}", calls[0].text());
    let calls = send(&telegram, album(2)).await?;
    assert!(calls[0].text().contains("2 foto tersimpan"), "{}", calls[0].text());

    // An open draft is not thrown away without asking.
    let calls = send(&telegram, vec![text("/start")]).await?;
    assert!(calls[0].text().contains("masih memiliki draft aktif"), "{}", calls[0].text());
    assert_eq!(photo_rows().await?.len(), 2);
    assert_eq!(draft_status().await?, "collecting_fields");
    Ok(())
}
