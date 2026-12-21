use app::config::services::WEAK_ADMIN_PASSWORD_MESSAGE;
use app::services::bot_handler;
use app::services::discord::{
    CALLBACK_CHANNEL_MESSAGE, CALLBACK_DEFERRED_CHANNEL_MESSAGE, CALLBACK_MODAL, CALLBACK_PONG,
    DiscordInteraction,
};
use app::services::seeder;
use ed25519_dalek::{Signer, SigningKey};
use laravel::db::{self, col, values};
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

fn sign_discord_body(ts: &str, body: &[u8]) -> String {
    let signing_key = SigningKey::from_bytes(&app::testing::TEST_DISCORD_SECRET_KEY);
    let mut msg = Vec::with_capacity(ts.len() + body.len());
    msg.extend_from_slice(ts.as_bytes());
    msg.extend_from_slice(body);
    hex::encode(signing_key.sign(&msg).to_bytes())
}

async fn post_signed_interaction(
    app: &Application,
    payload: &Value,
) -> laravel::testing::TestResponse {
    let body = serde_json::to_vec(payload).unwrap();
    let ts = "1797642000";
    let sig = sign_discord_body(ts, &body);
    app.post("/webhook/discord")
        .header("content-type", "application/json")
        .header("x-signature-ed25519", sig)
        .header("x-signature-timestamp", ts)
        .body(body)
        .await
}

#[laravel::test]
async fn health_and_discord_ed25519_signature_verification(app: Application) {
    let health = app.get("/health").await;
    health.assert_ok();
    assert_eq!(health.json()["status"], "ok");

    let ping = json!({
        "id": "1",
        "application_id": "1583642823926882326",
        "type": 1,
        "token": "tok"
    });
    app.post("/webhook/discord")
        .header("content-type", "application/json")
        .header("x-signature-ed25519", "deadbeef")
        .header("x-signature-timestamp", "1797642000")
        .body(serde_json::to_vec(&ping).unwrap())
        .await
        .assert_status(401);

    let ok = post_signed_interaction(&app, &ping).await;
    ok.assert_ok();
    assert_eq!(ok.json()["type"], CALLBACK_PONG);
}

#[laravel::test]
async fn default_minimal_free_d2p_flow(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;

    // Regression: spawned task inherits Laravel DB context
    let spawned_count = laravel::task::spawn(async { db::table("doc_types").count().await })
        .await
        .expect("spawn join")?;
    assert_eq!(spawned_count, 2); // D2P v1 + v2

    // Unauthorized user rejected with their ID
    let unauth = json!({
        "id": "10",
        "application_id": "1583642823926882326",
        "type": 2,
        "token": "tok_unauth",
        "user": { "id": "111222333", "username": "stranger" },
        "data": { "name": "start" }
    });
    let resp = post_signed_interaction(&app, &unauth).await;
    resp.assert_ok();
    assert!(resp.json()["data"]["content"].as_str().unwrap().contains("111222333"));

    // /start -> click D2P -> straight to photo upload (free mode!)
    let click_d2p = json!({
        "id": "12",
        "application_id": "1583642823926882326",
        "type": 3,
        "token": "tok_click",
        "channel_id": "999888777",
        "user": { "id": "809545341077946398", "username": "ardnoan" },
        "data": { "custom_id": "start_doc:d2p" }
    });
    let resp = post_signed_interaction(&app, &click_d2p).await;
    resp.assert_ok();
    assert_eq!(
        resp.json()["data"]["components"][0]["components"][0]["custom_id"],
        "create_doc"
    );

    // Upload 3 screenshots in one command
    let upload = json!({
        "id": "13",
        "application_id": "1583642823926882326",
        "type": 2,
        "token": "tok_up",
        "channel_id": "999888777",
        "user": { "id": "809545341077946398", "username": "ardnoan" },
        "data": {
            "name": "upload",
            "options": [
                { "name": "foto1", "type": 11, "value": "a1" },
                { "name": "foto2", "type": 11, "value": "a2" },
                { "name": "foto3", "type": 11, "value": "a3" }
            ],
            "resolved": {
                "attachments": {
                    "a1": { "id": "a1", "filename": "1.png", "url": "https://cdn.example.invalid/1.png", "content_type": "image/png" },
                    "a2": { "id": "a2", "filename": "2.png", "url": "https://cdn.example.invalid/2.png", "content_type": "image/png" },
                    "a3": { "id": "a3", "filename": "3.png", "url": "https://cdn.example.invalid/3.png", "content_type": "image/png" }
                }
            }
        }
    });
    let resp = post_signed_interaction(&app, &upload).await;
    resp.assert_ok();
    assert!(resp.json()["data"]["content"].as_str().unwrap().contains("3 foto tersimpan"));

    // /create_doc immediately validates & returns deferred response
    let create = json!({
        "id": "14",
        "application_id": "1583642823926882326",
        "type": 2,
        "token": "tok_create",
        "user": { "id": "809545341077946398", "username": "ardnoan" },
        "data": { "name": "create_doc" }
    });
    let settings = laravel::config().section::<app::config::services::BotSettings>().clone();
    let out = bot_handler::handle_interaction(&settings, serde_json::from_value(create).unwrap()).await?;
    assert_eq!(out.response["type"], CALLBACK_DEFERRED_CHANNEL_MESSAGE);
    assert!(out.deferred.is_some());

    Ok(())
}

#[laravel::test]
async fn custom_guided_doc_type_supports_back_and_validation(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;

    let schema_json = json!({
        "fields": [
            { "key": "project_name", "label": "Nama Project", "required": true },
            { "key": "notes", "label": "Catatan", "required": false }
        ],
        "photo_sections": [
            { "key": "pre_check", "label": "Pre-Check", "min_photos": 1 },
            { "key": "approval", "label": "Approval", "min_photos": 1 }
        ]
    })
    .to_string();

    let now = laravel::now();
    db::table("doc_types")
        .insert(values! {
            slug: "uat",
            name: "UAT Evidence",
            description: "Custom guided doc",
            output_format: "pdf",
            input_mode: "guided",
            schema_json: schema_json,
            is_active: true,
            created_at: now.clone(),
            updated_at: now,
        })
        .await?;

    let settings = laravel::config().section::<app::config::services::BotSettings>().clone();
    let make = |data: Value, kind: u8| -> DiscordInteraction {
        serde_json::from_value(json!({
            "id": "99",
            "application_id": "1583642823926882326",
            "type": kind,
            "token": "tok",
            "user": { "id": "809545341077946398", "username": "ardnoan" },
            "data": data
        }))
        .unwrap()
    };

    bot_handler::handle_interaction(&settings, make(json!({ "custom_id": "start_doc:uat" }), 3)).await?;
    let modal = bot_handler::handle_interaction(&settings, make(json!({ "custom_id": "open_field:project_name" }), 3)).await?;
    assert_eq!(modal.response["type"], CALLBACK_MODAL);

    bot_handler::handle_interaction(
        &settings,
        make(
            json!({
                "custom_id": "modal_field:project_name",
                "components": [{ "type": 1, "components": [{ "custom_id": "field_value", "value": "IBSS" }] }]
            }),
            5,
        ),
    )
    .await?;
    bot_handler::handle_interaction(&settings, make(json!({ "custom_id": "skip_field" }), 3)).await?;

    // Advance to approval, then go BACK to pre_check!
    let adv = bot_handler::handle_interaction(&settings, make(json!({ "custom_id": "next_section" }), 3)).await?;
    assert_eq!(adv.response["data"]["components"][0]["components"][0]["custom_id"], "prev_section");
    let back = bot_handler::handle_interaction(&settings, make(json!({ "custom_id": "prev_section" }), 3)).await?;
    assert!(back.response["data"]["content"].as_str().unwrap().contains("Pre-Check"));

    // Early create_doc fails validation
    let early = bot_handler::handle_interaction(&settings, make(json!({ "name": "create_doc" }), 2)).await?;
    assert_eq!(early.response["type"], CALLBACK_CHANNEL_MESSAGE);
    assert!(early.response["data"]["content"].as_str().unwrap().contains("Pre-Check"));

    Ok(())
}

#[laravel::test]
async fn web_admin_pages_and_inline_typst_editor_work(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;

    app.get("/admin").await.assert_redirect_to("/admin/login");
    app.post("/admin/login")
        .form(&[("password", "wrong")])
        .await
        .assert_redirect_to("/admin/login");

    let sess = json!({ "admin_authed": true });
    app.get("/admin").with_session(sess.clone()).await.assert_ok();
    app.get("/admin/doc-types").with_session(sess.clone()).await.assert_ok();
    app.get("/admin/doc-types/new").with_session(sess.clone()).await.assert_ok();
    app.get("/admin/doc-types/1").with_session(sess.clone()).await.assert_ok();
    app.get("/admin/users").with_session(sess.clone()).await.assert_ok();
    app.get("/admin/logs").with_session(sess.clone()).await.assert_ok();
    app.get("/admin/starters/d2p-typ").with_session(sess.clone()).await.assert_ok();
    app.get("/admin/starters/d2p-docx").with_session(sess.clone()).await.assert_ok();
    app.get("/admin/starters/d2p-schema").with_session(sess.clone()).await.assert_ok();

    // Create a new document type from /admin/doc-types/new
    app.post("/admin/doc-types")
        .with_session(sess.clone())
        .form(&[
            ("slug", "berita-acara"),
            ("name", "Berita Acara UAT"),
            ("description", "Dokumen UAT"),
            ("output_format", "docx"),
            ("input_mode", "free"),
            ("schema_text", ""),
        ])
        .await
        .assert_redirect_to("/admin/doc-types/3"); // ids 1 and 2 = D2P v1 and v2

    // Update whitelist creator name and ensure bot interaction preserves it
    app.post("/admin/users/1/name")
        .with_session(sess.clone())
        .form(&[("full_name", "Ardnoan Tester")])
        .await
        .assert_redirect_to("/admin/users");

    let settings = laravel::config().section::<app::config::services::BotSettings>().clone();
    let ping_user: DiscordInteraction = serde_json::from_value(json!({
        "id": "55",
        "application_id": "1583642823926882326",
        "type": 2,
        "token": "tok_name",
        "user": { "id": "809545341077946398", "username": "ardnoan", "global_name": "DifferentDiscordName" },
        "data": { "name": "help" }
    }))
    .unwrap();
    let _ = bot_handler::handle_interaction(&settings, ping_user).await?;
    let stored_name: Option<String> = db::table("discord_users")
        .filter(col("discord_user_id").eq("809545341077946398"))
        .value("full_name")
        .await?;
    assert_eq!(stored_name.as_deref(), Some("Ardnoan Tester"));

    // Also verify logs view renders cleanly when a row includes detailed metrics_json
    let now = laravel::now();
    let sample_metrics = json!({
        "db_load_ms": 10,
        "download_ms": 2100,
        "process_ms": 350,
        "render_ms": 620,
        "upload_ms": 480,
        "total_ms": 3560,
        "raw_total_kb": 1800,
        "processed_total_kb": 420,
        "output_kb": 450,
        "bottleneck": "download",
        "photos": [
            { "index": 1, "download_ms": 1050, "process_ms": 180, "raw_kb": 900, "out_kb": 210, "width": 1600, "height": 900 },
            { "index": 2, "download_ms": 1050, "process_ms": 170, "raw_kb": 900, "out_kb": 210, "width": 1600, "height": 900 }
        ]
    })
    .to_string();
    db::table("generation_logs")
        .insert(values! {
            session_id: 1i64,
            discord_user_id: "809545341077946398",
            doc_type_slug: "d2p",
            output_format: "pdf",
            photo_count: 2i32,
            duration_ms: 3560i64,
            status: "success",
            error_message: Option::<String>::None,
            metrics_json: sample_metrics,
            created_at: now.clone(),
            updated_at: now,
        })
        .await?;
    let dash = app.get("/admin").with_session(sess.clone()).await;
    dash.assert_ok();
    assert!(dash.text().contains("Rata-rata Breakdown Waktu Proses"));
    let logs = app.get("/admin/logs").with_session(sess.clone()).await;
    logs.assert_ok();
    assert!(logs.text().contains("Bottleneck: download"));
    assert!(logs.text().contains("dl 2100ms"));

    // Save edited Typst template inline -> creates version 2
    app.post("/admin/doc-types/1/templates/typst")
        .with_session(sess)
        .form(&[
            ("filename", "d2p_custom.typ"),
            ("typst_source", "#import sys: inputs\n#for p in inputs.photos [#image(p.path)]\n"),
        ])
        .await
        .assert_redirect_to("/admin/doc-types/1");

    let v2_count = db::table("doc_templates")
        .filter(col("doc_type_id").eq(1i64) & col("version").eq(2i32))
        .count()
        .await?;
    assert_eq!(v2_count, 1);

    Ok(())
}

fn weak_admin_password_app() -> Application {
    app::testing::configure()
        .with_env("ADMIN_PASSWORD", "admin123")
        .create()
}

#[laravel::test(app = weak_admin_password_app)]
async fn weak_admin_password_locks_login(app: Application) {
    app.get("/admin/login")
        .await
        .assert_ok()
        .assert_see(WEAK_ADMIN_PASSWORD_MESSAGE)
        .assert_dont_see("Masuk ke Dashboard");

    app.post("/admin/login")
        .form(&[("password", "admin123")])
        .await
        .assert_redirect_to("/admin/login")
        .assert_session_has("flash_error", WEAK_ADMIN_PASSWORD_MESSAGE)
        .assert_session_missing("admin_authed");

    app.get("/admin").await.assert_redirect_to("/admin/login");
}

#[laravel::test(app = weak_admin_password_app)]
async fn weak_admin_password_rejects_existing_admin_session(app: Application) {
    app.get("/admin")
        .with_session(json!({ "admin_authed": true }))
        .await
        .assert_redirect_to("/admin/login");
}

#[laravel::test]
async fn valid_admin_password_logs_in(app: Application) {
    app.post("/admin/login")
        .form(&[("password", "test-admin-pw")])
        .await
        .assert_redirect_to("/admin")
        .assert_session_has("admin_authed", true);
}

fn padded_admin_password_app() -> Application {
    app::testing::configure()
        .with_env("ADMIN_PASSWORD", "abcdefghijkl ")
        .create()
}

#[laravel::test(app = padded_admin_password_app)]
async fn admin_password_with_surrounding_spaces_logs_in(app: Application) {
    app.post("/admin/login")
        .form(&[("password", "abcdefghijkl")])
        .await
        .assert_redirect_to("/admin")
        .assert_session_has("admin_authed", true);
}

// 5 attempts per 15 minutes gives one attempt back every 3 minutes.
const LOGIN_THROTTLED_MESSAGE: &str = "Terlalu banyak percobaan login. Coba lagi dalam 3 menit.";

async fn post_login(app: &Application, password: &str) -> TestResponse {
    app.post("/admin/login")
        .form(&[("password", password)])
        .await
}

fn assert_wrong_password(response: &TestResponse) {
    response
        .assert_redirect_to("/admin/login")
        .assert_session_has("flash_error", "Password admin salah.")
        .assert_session_missing("admin_authed");
}

fn assert_login_throttled(response: &TestResponse) {
    response
        .assert_redirect_to("/admin/login")
        .assert_session_has("flash_error", LOGIN_THROTTLED_MESSAGE)
        .assert_session_missing("admin_authed");
}

#[laravel::test]
async fn admin_login_is_throttled_per_ip(app: Application) {
    for _ in 0..5 {
        assert_wrong_password(&post_login(&app, "wrong").await);
    }

    // Locked: even the correct password is not checked.
    assert_login_throttled(&post_login(&app, "test-admin-pw").await);

    // A spoofed X-Forwarded-For does not change the client IP, because no proxy is trusted.
    let spoofed = app
        .post("/admin/login")
        .header("x-forwarded-for", "1.2.3.4")
        .form(&[("password", "test-admin-pw")])
        .await;
    assert_login_throttled(&spoofed);
}

fn trusted_proxy_app() -> Application {
    app::testing::configure()
        .with_env("TRUSTED_PROXIES", "*")
        .create()
}

async fn post_login_from(app: &Application, forwarded_for: &str, password: &str) -> TestResponse {
    app.post("/admin/login")
        .header("x-forwarded-for", forwarded_for)
        .form(&[("password", password)])
        .await
}

#[laravel::test(app = trusted_proxy_app)]
async fn trusted_proxy_forwarded_ip_gets_its_own_bucket(app: Application) {
    for _ in 0..5 {
        assert_wrong_password(&post_login_from(&app, "1.2.3.4", "wrong").await);
    }
    assert_login_throttled(&post_login_from(&app, "1.2.3.4", "test-admin-pw").await);

    // Behind a trusted proxy, another forwarded client IP has its own attempt bucket.
    post_login_from(&app, "5.6.7.8", "test-admin-pw")
        .await
        .assert_redirect_to("/admin")
        .assert_session_has("admin_authed", true);
}

#[laravel::test]
async fn successful_login_clears_attempts(app: Application) {
    for _ in 0..4 {
        assert_wrong_password(&post_login(&app, "wrong").await);
    }

    post_login(&app, "test-admin-pw")
        .await
        .assert_redirect_to("/admin")
        .assert_session_has("admin_authed", true);

    for _ in 0..5 {
        assert_wrong_password(&post_login(&app, "wrong").await);
    }
}

async fn doc_type_id_by_slug(slug: &str) -> laravel::Result<i64> {
    let id: Option<i64> = db::table("doc_types")
        .filter(col("slug").eq(slug))
        .value("id")
        .await?;
    Ok(id.unwrap_or_else(|| panic!("doc type `{slug}` missing")))
}

async fn active_labels(doc_type_id: i64, format: &str) -> laravel::Result<Vec<String>> {
    #[derive(db::FromRow)]
    struct LabelRow {
        label: Option<String>,
    }
    let rows: Vec<LabelRow> = db::table("doc_templates")
        .select(["label"])
        .filter(
            col("doc_type_id").eq(doc_type_id)
                & col("format").eq(format)
                & col("is_active").eq(true),
        )
        .order_by(col("id").asc())
        .get()
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| r.label.unwrap_or_default())
        .collect())
}

#[laravel::test]
async fn fresh_install_seeds_d2p_v1_and_v2(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;

    #[derive(db::FromRow)]
    struct VersionRow {
        family: Option<String>,
        version: i32,
        is_active: bool,
        output_format: String,
    }
    let v1: VersionRow = db::table("doc_types")
        .select(["family", "version", "is_active", "output_format"])
        .filter(col("slug").eq("d2p"))
        .first()
        .await?
        .expect("d2p v1");
    assert_eq!(v1.family.as_deref(), Some("d2p"));
    assert_eq!(v1.version, 1);

    let v2: VersionRow = db::table("doc_types")
        .select(["family", "version", "is_active", "output_format"])
        .filter(col("slug").eq("d2p-v2"))
        .first()
        .await?
        .expect("d2p v2");
    assert_eq!(v2.family.as_deref(), Some("d2p"));
    assert_eq!(v2.version, 2);
    assert!(v2.is_active);
    assert_eq!(v2.output_format, "pdf");

    let v1_id = doc_type_id_by_slug("d2p").await?;
    let v2_id = doc_type_id_by_slug("d2p-v2").await?;
    assert_eq!(
        active_labels(v1_id, "typst").await?,
        vec!["Foto saja (3 per halaman)"]
    );
    assert_eq!(active_labels(v2_id, "typst").await?, vec!["Nama + tanggal"]);

    let types_before = db::table("doc_types").count().await?;
    let templates_before = db::table("doc_templates").count().await?;
    seeder::ensure_seeded().await?;
    assert_eq!(db::table("doc_types").count().await?, types_before);
    assert_eq!(db::table("doc_templates").count().await?, templates_before);
    assert_eq!(types_before, 2);

    Ok(())
}

#[laravel::test]
async fn seeder_keeps_admin_labels(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;

    db::table("doc_templates")
        .filter(col("doc_type_id").eq(v1_id) & col("format").eq("typst"))
        .update(values! { label: "Custom" })
        .await?;
    seeder::ensure_seeded().await?;

    assert_eq!(active_labels(v1_id, "typst").await?, vec!["Custom"]);
    Ok(())
}

#[laravel::test]
async fn upload_replaces_only_same_label(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let src = b"#import sys: inputs\n".to_vec();

    let (same_id, same_ver) = bot_handler::save_new_template(
        v1_id,
        "foto.typ",
        "typst",
        "Foto saja (3 per halaman)",
        src.clone(),
    )
    .await?;
    assert_eq!(same_ver, 2);
    assert_eq!(
        active_labels(v1_id, "typst").await?,
        vec!["Foto saja (3 per halaman)"]
    );
    let active_id: Option<i64> = db::table("doc_templates")
        .filter(
            col("doc_type_id").eq(v1_id) & col("format").eq("typst") & col("is_active").eq(true),
        )
        .value("id")
        .await?;
    assert_eq!(active_id, Some(same_id));

    bot_handler::save_new_template(v1_id, "lain.typ", "typst", "Lain", src).await?;
    assert_eq!(
        active_labels(v1_id, "typst").await?,
        vec!["Foto saja (3 per halaman)", "Lain"]
    );

    assert_eq!(
        bot_handler::label_from_filename("d2p_starter.typ"),
        "d2p_starter"
    );
    assert_eq!(
        bot_handler::label_from_filename("laporan.v2.docx"),
        "laporan.v2"
    );
    assert_eq!(
        bot_handler::label_from_filename("tanpa-ekstensi"),
        "tanpa-ekstensi"
    );
    Ok(())
}
