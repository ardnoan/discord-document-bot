//! English and Indonesian: English unless someone chose, on the web and in the bot.

use app::config::services::BotSettings;
use app::services::seeder;
use app::services::telegram::TelegramClient;
use app::services::telegram_bot::{self, plan};
use ed25519_dalek::{Signer, SigningKey};
use laravel::db::{self, col, values};
use laravel::prelude::*;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

#[path = "support/fake_telegram.rs"]
#[allow(dead_code)]
mod fake_telegram;

use fake_telegram::{Call, FakeTelegram, TOKEN};

const BUDI: i64 = 700100200;
const DISCORD_ADMIN: &str = "809545341077946398";

/// The app as it runs without `DEFAULT_LANGUAGE`.
fn create() -> Application {
    app::testing::configure()
        .with_envs([("DEFAULT_LANGUAGE", "en"), ("APP_URL", "http://docbot.test")])
        .create()
}

// ---- Web admin

#[laravel::test(app = create)]
async fn the_login_page_switches_language(app: Application) {
    let page = app.get("/admin/login").await;
    page.assert_ok()
        .assert_see_html("<html lang=\"en\">")
        .assert_see("Log in")
        .assert_dont_see("Masuk");

    let chosen = app
        .post("/language")
        .header("referer", "http://docbot.test/admin/login")
        .form([("language", "id")])
        .await;
    chosen.assert_redirect_to("/admin/login");
    let page = app.get("/admin/login").with_cookies_from(&chosen).await;
    page.assert_ok()
        .assert_see_html("<html lang=\"id\">")
        .assert_see("Masuk")
        .assert_dont_see("Log in");

    // The choice is not part of the login session, so logging out keeps it.
    let wrong = app
        .post("/admin/login")
        .with_cookies_from(&chosen)
        .form([("password", "salah")])
        .await;
    wrong.assert_session_has("flash_error", "Password admin salah.");
    let wrong = app
        .post("/admin/login")
        .form([("password", "salah")])
        .await;
    wrong.assert_session_has("flash_error", "Wrong admin password.");

    app.post("/language")
        .form([("language", "fr")])
        .await
        .assert_status(422);
}

#[laravel::test(app = create)]
async fn every_admin_page_has_both_languages(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let session = json!({ "admin_authed": true });
    let id = app
        .post("/language")
        .form([("language", "id")])
        .await;
    for (path, english, indonesian) in [
        ("/admin", "Overview of the document bot", "Ringkasan bot dokumen"),
        ("/admin/doc-types", "Create new version", "Buat versi baru"),
        ("/admin/doc-types/new", "Document identity", "Identitas dokumen"),
        ("/admin/doc-types/1", "File name pattern", "Pola nama file"),
        ("/admin/users", "Add or change a user", "Tambah atau ubah user"),
        ("/admin/logs", "What the colors mean", "Arti warna"),
    ] {
        let page = app.get(path).with_session(session.clone()).await;
        page.assert_ok()
            .assert_see(english)
            .assert_see("Log out")
            .assert_dont_see(indonesian)
            .assert_dont_see_html(">Keluar<");
        let page = app
            .get(path)
            .with_session(session.clone())
            .with_cookies_from(&id)
            .await;
        page.assert_ok()
            .assert_see(indonesian)
            .assert_see_html(">Keluar<")
            .assert_dont_see(english);
    }
    let saved = app
        .post("/admin/users")
        .with_session(session)
        .form([("platform", "discord"), ("user_id", "abc"), ("role", "user")])
        .await;
    saved.assert_session_has("flash_error", "The Discord ID must be a number, not a username.");
    Ok(())
}

// ---- Telegram

async fn send(telegram: &FakeTelegram, updates: Vec<Value>) -> laravel::Result<Vec<Call>> {
    let client = TelegramClient::with_api_base(TOKEN, &telegram.base());
    let settings = laravel::config().section::<BotSettings>().clone();
    for work in plan(updates) {
        telegram_bot::handle(&client, &settings, work).await?;
    }
    Ok(telegram.take())
}

fn message(extra: Value) -> Value {
    let mut message = json!({
        "message_id": 10,
        "from": { "id": BUDI, "is_bot": false, "first_name": "Budi" },
        "chat": { "id": BUDI, "type": "private" },
    });
    for (key, value) in extra.as_object().unwrap() {
        message[key] = value.clone();
    }
    json!({ "update_id": 1, "message": message })
}

fn text(text: &str) -> Value {
    message(json!({ "text": text }))
}

fn press(data: &str) -> Value {
    json!({ "update_id": 1, "callback_query": {
        "id": "cb1",
        "from": { "id": BUDI, "is_bot": false, "first_name": "Budi" },
        "message": { "message_id": 77, "chat": { "id": BUDI, "type": "private" } },
        "data": data,
    }})
}

fn said<'a>(calls: &'a [Call], method: &str) -> &'a str {
    calls
        .iter()
        .find(|call| call.method == method)
        .unwrap_or_else(|| panic!("no {method} in {calls:?}"))
        .text()
}

async fn allow_budi() -> laravel::Result<()> {
    let now = laravel::now();
    db::table("discord_users")
        .insert(values! {
            discord_user_id: format!("tg:{BUDI}"),
            username: Option::<String>::None,
            full_name: "Budi Santoso",
            role: "user",
            is_allowed: true,
            created_at: now.clone(),
            updated_at: now,
        })
        .await?;
    Ok(())
}

#[laravel::test(app = create)]
async fn telegram_users_choose_their_language(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let telegram = FakeTelegram::start();
    let calls = send(&telegram, vec![text("/start")]).await?;
    assert!(said(&calls, "sendMessage").contains("not allowed to use this bot yet"));

    allow_budi().await?;
    let calls = send(&telegram, vec![text("/start")]).await?;
    assert!(said(&calls, "sendMessage").contains("Welcome to"));
    let choice = calls[0].buttons()[0].to_string();
    let calls = send(&telegram, vec![press(&choice)]).await?;
    assert!(said(&calls, "editMessageText").contains("Send your photos"));

    let calls = send(&telegram, vec![text("/language")]).await?;
    // The draft's step keeps its buttons: only one call, the menu itself.
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].buttons(), ["lang:en", "lang:id"]);
    assert!(calls[0].text().contains("English"));

    let calls = send(&telegram, vec![press("lang:id")]).await?;
    assert!(said(&calls, "editMessageText").contains("Bot sekarang memakai"));
    assert!(calls.iter().all(|call| call.method != "editMessageReplyMarkup"));
    let menu = calls
        .iter()
        .find(|call| call.method == "setMyCommands")
        .expect("the chat's command menu follows");
    assert_eq!(menu.params["scope"]["chat_id"], BUDI);
    assert_eq!(menu.params["commands"][0]["description"], "Pilih dokumen dan mulai draft baru");

    let calls = send(&telegram, vec![text("/status")]).await?;
    assert!(said(&calls, "sendMessage").contains("Total Foto"));
    let refused = message(json!({ "document": { "file_id": "x", "mime_type": "text/plain" } }));
    let calls = send(&telegram, vec![refused.clone()]).await?;
    assert!(said(&calls, "sendMessage").contains("bukan gambar"));

    send(&telegram, vec![press("lang:en")]).await?;
    let calls = send(&telegram, vec![refused]).await?;
    assert!(said(&calls, "sendMessage").contains("not a JPG"));
    let calls = send(&telegram, vec![text("/help")]).await?;
    assert!(said(&calls, "sendMessage").contains("/language"));
    Ok(())
}

/// Photos are decoded on another thread, where the language has to come along.
#[laravel::test(app = create)]
async fn failures_from_other_threads_are_translated(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    allow_budi().await?;
    let telegram = FakeTelegram::start();
    telegram.serve_file(b"not a photo");
    let photo = message(json!({ "photo": [{ "file_id": "p", "width": 9, "height": 9 }] }));
    for (language, expected) in [
        ("lang:en", ["Could not process photo #1", "could not be decoded", "Your draft is still saved"]),
        ("lang:id", ["Gagal memproses foto #1", "Gagal mendekode gambar", "Draft Anda tetap tersimpan"]),
    ] {
        send(&telegram, vec![press(language)]).await?;
        let calls = send(&telegram, vec![text("/start")]).await?;
        let choice = calls[0].buttons()[0].to_string();
        send(&telegram, vec![press(&choice)]).await?;
        send(&telegram, vec![photo.clone()]).await?;
        let calls = send(&telegram, vec![text("/create_doc")]).await?;
        let failure = calls
            .iter()
            .rfind(|call| call.method == "editMessageText")
            .expect("the failure is shown")
            .text();
        for part in expected {
            assert!(failure.contains(part), "{part} not in {failure}");
        }
    }
    Ok(())
}

// ---- Discord

async fn interact(app: &Application, kind: u8, data: Value) -> Value {
    let body = serde_json::to_vec(&json!({
        "id": "1",
        "application_id": "1583642823926882326",
        "type": kind,
        "token": "tok",
        "user": { "id": DISCORD_ADMIN, "username": "ardnoan" },
        "data": data,
    }))
    .unwrap();
    let ts = "1797642000";
    let key = SigningKey::from_bytes(&app::testing::TEST_DISCORD_SECRET_KEY);
    let signature = key.sign(&[ts.as_bytes(), &body].concat());
    let resp = app
        .post("/webhook/discord")
        .header("content-type", "application/json")
        .header("x-signature-ed25519", hex::encode(signature.to_bytes()))
        .header("x-signature-timestamp", ts)
        .body(body)
        .await;
    resp.assert_ok();
    resp.json()["data"].clone()
}

#[laravel::test(app = create)]
async fn discord_users_choose_their_language(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let content = |data: &Value| data["content"].as_str().unwrap().to_string();
    let status = || json!({ "name": "status" });
    assert!(content(&interact(&app, 2, status()).await).contains("no active draft"));

    let menu = interact(&app, 2, json!({ "name": "language" })).await;
    let buttons = &menu["components"][0]["components"];
    assert_eq!(buttons[0]["label"], "English");
    assert_eq!(buttons[1]["custom_id"], "lang:id");
    let chosen = interact(&app, 3, json!({ "custom_id": "lang:id" })).await;
    assert!(content(&chosen).contains("Bahasa Indonesia"));
    assert!(content(&interact(&app, 2, status()).await).contains("Tidak ada draft aktif"));

    let saved: Option<Option<String>> = db::table("discord_users")
        .filter(col("discord_user_id").eq(DISCORD_ADMIN))
        .value("language")
        .await?;
    assert_eq!(saved.flatten().as_deref(), Some("id"));
    Ok(())
}
