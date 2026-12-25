use app::config::services::WEAK_ADMIN_PASSWORD_MESSAGE;
use app::services::bot_handler;
use app::services::catalog;
use app::services::preview;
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

#[path = "support/fake_discord.rs"]
mod fake_discord;

use fake_discord::FakeDiscord;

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
    assert_eq!(spawned_count, 3); // D2P v1, v2 and v3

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
        .assert_redirect_to("/admin/doc-types/4"); // ids 1 to 3 = D2P v1 to v3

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
    // Judul panel selalu tampil; hanya legenda metrik yang membuktikan data waktu ter-render.
    assert!(dash.text().contains("Unduh foto: 2100 ms"));
    assert!(!dash.text().contains("Belum ada data waktu"));
    let logs = app.get("/admin/logs").with_session(sess.clone()).await;
    logs.assert_ok();
    assert!(logs.text().contains("Terlama: unduh"));
    assert!(logs.text().contains("unduh 2100 ms"));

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
        .assert_see(&WEAK_ADMIN_PASSWORD_MESSAGE)
        .assert_dont_see_html("name=\"password\"");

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
    assert_eq!(types_before, 3);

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
/// Empty the document tables the boot seeder filled, as on a database before any seed.
async fn clear_doc_types() -> laravel::Result<()> {
    db::table("doc_templates")
        .filter(col("id").gt(0))
        .delete()
        .await?;
    db::table("doc_types")
        .filter(col("id").gt(0))
        .delete()
        .await?;
    Ok(())
}

/// Old install before the versions migration ran: only D2P v1 and its template, no v2.
async fn insert_existing_v1_install() -> laravel::Result<i64> {
    clear_doc_types().await?;
    let now = laravel::now();
    let v1_id: i64 = db::table("doc_types")
        .insert_get_id(
            values! {
                slug: "d2p",
                name: "D2P (Document to Production)",
                description: "lama",
                output_format: "pdf",
                input_mode: "free",
                schema_json: "{}",
                is_active: true,
                family: "d2p",
                version: 1,
                created_at: now.clone(),
                updated_at: now.clone(),
            },
            "id",
        )
        .await?;
    db::table("doc_templates")
        .insert(values! {
            doc_type_id: v1_id,
            version: 1,
            filename: "d2p_starter.typ",
            format: "typst",
            content_bytes: seeder::STARTER_D2P_TYPST.as_bytes().to_vec(),
            is_active: true,
            label: Option::<String>::None,
            created_at: now.clone(),
            updated_at: now,
        })
        .await?;
    Ok(v1_id)
}

#[laravel::test]
async fn migration_creates_v2_on_existing_install(_app: Application) -> laravel::Result<()> {
    // Empty database = fresh install: the migration step leaves it to the seeder.
    clear_doc_types().await?;
    let created = db::transaction(async |tx| seeder::create_d2p_v2_if_missing(tx).await).await?;
    assert!(!created);
    assert_eq!(db::table("doc_types").count().await?, 0);

    insert_existing_v1_install().await?;
    let created = db::transaction(async |tx| seeder::create_d2p_v2_if_missing(tx).await).await?;
    assert!(created);

    #[derive(db::FromRow)]
    struct V2Row {
        id: i64,
        name: String,
        family: Option<String>,
        version: i32,
        is_active: bool,
        output_format: String,
        input_mode: String,
    }
    let v2: V2Row = db::table("doc_types")
        .select([
            "id",
            "name",
            "family",
            "version",
            "is_active",
            "output_format",
            "input_mode",
        ])
        .filter(col("slug").eq("d2p-v2"))
        .first()
        .await?
        .expect("d2p-v2 created");
    assert_eq!(v2.name, "D2P (Document to Production)");
    assert_eq!(v2.family.as_deref(), Some("d2p"));
    assert_eq!(v2.version, 2);
    assert!(v2.is_active);
    assert_eq!(
        (v2.output_format.as_str(), v2.input_mode.as_str()),
        ("pdf", "free")
    );

    #[derive(db::FromRow)]
    struct TplRow {
        version: i32,
        filename: String,
        format: String,
        content_bytes: Vec<u8>,
        is_active: bool,
        label: Option<String>,
    }
    let tpls: Vec<TplRow> = db::table("doc_templates")
        .select([
            "version",
            "filename",
            "format",
            "content_bytes",
            "is_active",
            "label",
        ])
        .filter(col("doc_type_id").eq(v2.id))
        .get()
        .await?;
    assert_eq!(tpls.len(), 1);
    let tpl = &tpls[0];
    assert_eq!(tpl.label.as_deref(), Some("Nama + tanggal"));
    assert_eq!(
        (tpl.version, tpl.filename.as_str(), tpl.format.as_str()),
        (1, "d2p_v2.typ", "typst")
    );
    assert!(tpl.is_active);
    assert_eq!(
        tpl.content_bytes,
        include_bytes!("../resources/templates/d2p_v2.typ").to_vec()
    );

    let types_before = db::table("doc_types").count().await?;
    let templates_before = db::table("doc_templates").count().await?;
    let created = db::transaction(async |tx| seeder::create_d2p_v2_if_missing(tx).await).await?;
    assert!(!created);
    assert_eq!(db::table("doc_types").count().await?, types_before);
    assert_eq!(db::table("doc_templates").count().await?, templates_before);
    Ok(())
}

#[laravel::test]
async fn migration_adds_capture_d2p_and_keeps_chosen_names(_app: Application) -> laravel::Result<()> {
    let run = || {
        db::transaction(async |tx| {
            let renamed = seeder::rename_default_d2p_files(tx).await?;
            Ok((renamed, seeder::create_capture_d2p_if_missing(tx).await?))
        })
    };
    clear_doc_types().await?;
    assert_eq!(run().await?, (0, false), "a fresh install is left to the seeder");

    let v1_id = insert_existing_v1_install().await?;
    let now = laravel::now();
    for (slug, family, version, schema_json) in [
        ("d2p-v2", "d2p", 2, r#"{"filename_template":"{slug}-{tanggal}-{jam}"}"#),
        // An admin's own version 3, with a name they chose.
        ("d2p-v3", "d2p", 3, r#"{"filename_template":"D2P_{pembuat}"}"#),
        ("rusak", "d2p", 4, "bukan json"),
        ("uat", "uat", 1, "{}"),
        ("d2p-v5", "lain", 1, "{}"),
    ] {
        db::table("doc_types")
            .insert(values! {
                slug: slug, name: slug, description: "", output_format: "pdf", input_mode: "free",
                schema_json: schema_json, is_active: true, family: family, version: version,
                created_at: now.clone(), updated_at: now.clone(),
            })
            .await?;
    }
    assert_eq!(run().await?, (2, true));

    let pattern = async |id: i64| -> laravel::Result<Option<String>> {
        Ok(stored_schema(id).await?.filename_template)
    };
    let id = async |slug: &str| doc_type_id_by_slug(slug).await;
    assert_eq!(pattern(v1_id).await?.as_deref(), Some("Capture D2P {tanggal}"));
    assert_eq!(pattern(id("d2p-v2").await?).await?.as_deref(), Some("Capture D2P {tanggal}"));
    assert_eq!(pattern(id("d2p-v3").await?).await?.as_deref(), Some("D2P_{pembuat}"));
    assert_eq!(pattern(id("uat").await?).await?, None, "other documents keep their name");
    // Version 5's slug belongs to someone else, so it is the next free one.
    let capture = stored_schema(id("d2p-v6").await?).await?;
    assert_eq!(capture.filename_template.as_deref(), Some("Capture D2P {tanggal} {aplikasi}"));
    assert_eq!(active_labels(id("d2p-v6").await?, "typst").await?, vec!["Ringkas"]);
    Ok(())
}

#[laravel::test]
async fn migration_skips_v2_when_family_version_taken(_app: Application) -> laravel::Result<()> {
    insert_existing_v1_install().await?;
    // An admin already made (family d2p, version 2) under another slug.
    let now = laravel::now();
    db::table("doc_types")
        .insert(values! {
            slug: "d2p-kedua",
            name: "D2P kedua",
            description: "",
            output_format: "pdf",
            input_mode: "free",
            schema_json: "{}",
            is_active: true,
            family: "d2p",
            version: 2,
            created_at: now.clone(),
            updated_at: now,
        })
        .await?;
    let created = db::transaction(async |tx| seeder::create_d2p_v2_if_missing(tx).await).await?;
    assert!(!created);
    assert!(
        !db::table("doc_types")
            .filter(col("slug").eq("d2p-v2"))
            .exists()
            .await?
    );
    Ok(())
}

#[laravel::test]
async fn seeder_fills_null_labels_like_production(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;

    db::table("doc_templates")
        .filter(col("doc_type_id").eq(v1_id))
        .update(values! { label: Option::<String>::None })
        .await?;
    let now = laravel::now();
    let old_id: i64 = db::table("doc_templates")
        .insert_get_id(
            values! {
                doc_type_id: v1_id,
                version: 0,
                filename: "foto_lama.typ",
                format: "typst",
                content_bytes: b"#import sys: inputs\n".to_vec(),
                is_active: false,
                label: Option::<String>::None,
                created_at: now.clone(),
                updated_at: now,
            },
            "id",
        )
        .await?;

    seeder::ensure_seeded().await?;

    assert_eq!(
        active_labels(v1_id, "typst").await?,
        vec!["Foto saja (3 per halaman)"]
    );
    assert_eq!(active_labels(v1_id, "docx").await?, vec!["d2p_starter"]);
    let old_label: Option<Option<String>> = db::table("doc_templates")
        .filter(col("id").eq(old_id))
        .value("label")
        .await?;
    assert_eq!(old_label.flatten().as_deref(), Some("foto_lama"));
    Ok(())
}

#[laravel::test]
async fn discord_upload_reuses_latest_active_label(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let src = b"#import sys: inputs\n".to_vec();

    // One active Typst template: its label is reused.
    assert_eq!(
        bot_handler::discord_upload_label(v1_id, "typst", "baru.typ").await?,
        "Foto saja (3 per halaman)"
    );
    // Several active ones: the newest wins; inactive and other formats don't count.
    bot_handler::save_new_template(v1_id, "lain.typ", "typst", "Lain", src.clone()).await?;
    assert_eq!(
        bot_handler::discord_upload_label(v1_id, "typst", "baru.typ").await?,
        "Lain"
    );
    assert_eq!(
        bot_handler::discord_upload_label(v1_id, "docx", "baru.docx").await?,
        "d2p_starter"
    );
    db::table("doc_templates")
        .filter(col("doc_type_id").eq(v1_id) & col("format").eq("docx"))
        .update(values! { is_active: false })
        .await?;
    // No active template of this format: the filename stem.
    assert_eq!(
        bot_handler::discord_upload_label(v1_id, "docx", "laporan.v3.docx").await?,
        "laporan.v3"
    );
    Ok(())
}

#[laravel::test]
async fn admin_save_rejects_reserved_field_key(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let before: Option<String> = db::table("doc_types")
        .filter(col("id").eq(v1_id))
        .value("schema_json")
        .await?;
    let sess = json!({ "admin_authed": true });
    let reserved = "fields:\n  - key: tanggal\n    label: Tanggal\n";

    let resp = app
        .post(&format!("/admin/doc-types/{v1_id}"))
        .with_session(sess.clone())
        .form(&[
            ("name", "D2P"),
            ("description", ""),
            ("output_format", "pdf"),
            ("input_mode", "free"),
            ("schema_text", reserved),
        ])
        .await;
    resp.assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    let error = flash_error_of(&resp);
    assert!(
        error.contains("\"tanggal\"") && error.contains("tanggal_kerja"),
        "{error}"
    );
    assert_eq!(error.matches("Schema tidak valid").count(), 1, "{error}");
    let after: Option<String> = db::table("doc_types")
        .filter(col("id").eq(v1_id))
        .value("schema_json")
        .await?;
    assert_eq!(after, before);

    let resp = app
        .post("/admin/doc-types")
        .with_session(sess)
        .form(&[
            ("slug", "kunci-bawaan"),
            ("name", "Kunci bawaan"),
            ("description", ""),
            ("output_format", "pdf"),
            ("input_mode", "free"),
            ("schema_text", reserved),
        ])
        .await;
    resp.assert_redirect_to("/admin/doc-types");
    assert!(flash_error_of(&resp).contains("tanggal_kerja"));
    assert!(
        !db::table("doc_types")
            .filter(col("slug").eq("kunci-bawaan"))
            .exists()
            .await?
    );
    Ok(())
}

#[laravel::test]
async fn stored_schema_with_reserved_key_still_generates(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    // Stored before the reserved-key rule existed.
    let stored = r#"{"fields":[{"key":"tanggal","label":"Tanggal"}]}"#;
    db::table("doc_types")
        .filter(col("id").eq(v1_id))
        .update(values! { schema_json: stored })
        .await?;

    let doc_type: app::services::doc_service::DocTypeRow = db::table("doc_types")
        .filter(col("id").eq(v1_id))
        .first()
        .await?
        .expect("v1");
    let schema = app::domain::schema::DocSchema::from_json(&doc_type.schema_json)
        .expect("stored schema with a reserved key still loads");
    let now = laravel::now();
    let session_id: i64 = db::table("doc_sessions")
        .insert_get_id(
            values! {
                discord_user_id: "809545341077946398",
                doc_type_id: v1_id,
                status: "collecting_photos",
                current_step_key: Option::<String>::None,
                fields_data: r#"{"tanggal":"kemarin"}"#,
                created_at: now.clone(),
                updated_at: now,
            },
            "id",
        )
        .await?;
    let session: app::services::doc_service::DocSessionRow = db::table("doc_sessions")
        .filter(col("id").eq(session_id))
        .first()
        .await?
        .expect("session");
    let dc = app::services::discord::DiscordClient::new("t".into(), "1".into());
    let creator = test_creator();
    let doc = app::services::doc_service::generate_document_for_session(
        &dc, &session, &doc_type, &schema, &creator,
    )
    .await?;
    assert!(doc.bytes.starts_with(b"%PDF"));
    Ok(())
}

fn test_creator() -> app::services::typst_gen::CreatorInfo {
    app::services::typst_gen::CreatorInfo {
        discord_id: "809545341077946398".into(),
        display_name: "Ardi Noan".into(),
        username: "ardnoan".into(),
        role: "admin".into(),
    }
}

const ADMIN_KEY: &str = "809545341077946398";

async fn active_template_id(doc_type_id: i64, format: &str) -> laravel::Result<i64> {
    let id: Option<i64> = db::table("doc_templates")
        .filter(
            col("doc_type_id").eq(doc_type_id)
                & col("format").eq(format)
                & col("is_active").eq(true),
        )
        .order_by(col("version").desc())
        .order_by(col("id").desc())
        .value("id")
        .await?;
    Ok(id.unwrap_or_else(|| panic!("no active {format} template for {doc_type_id}")))
}

/// Latest session of the admin user: (id, status, template_id).
async fn latest_session() -> laravel::Result<app::services::doc_service::DocSessionRow> {
    Ok(db::table("doc_sessions")
        .filter(col("discord_user_id").eq(ADMIN_KEY))
        .order_by(col("id").desc())
        .first()
        .await?
        .expect("session"))
}

async fn generate_latest_session() -> laravel::Result<app::services::doc_service::GeneratedDocument>
{
    let session = latest_session().await?;
    let doc_type: app::services::doc_service::DocTypeRow = db::table("doc_types")
        .filter(col("id").eq(session.doc_type_id))
        .first()
        .await?
        .expect("doc type");
    let schema = app::domain::schema::DocSchema::from_json(&doc_type.schema_json).unwrap();
    let dc = app::services::discord::DiscordClient::new("t".into(), "1".into());
    app::services::doc_service::generate_document_for_session(
        &dc,
        &session,
        &doc_type,
        &schema,
        &test_creator(),
    )
    .await
}

#[laravel::test]
async fn catalog_lists_active_version_template_pairs(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let v2_id = doc_type_id_by_slug("d2p-v2").await?;
    let v1_tpl = active_template_id(v1_id, "typst").await?;
    let v2_tpl = active_template_id(v2_id, "typst").await?;

    let v3_id = doc_type_id_by_slug("d2p-v3").await?;
    let v3_tpl = active_template_id(v3_id, "typst").await?;

    // v1 is PDF, so its active DOCX starter is not offered.
    let choices = catalog::list_choices().await?;
    let pairs: Vec<(&str, &str)> = choices
        .iter()
        .map(|c| (c.id.as_str(), c.label.as_str()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            (
                catalog::choice_id(v1_id, v1_tpl).as_str(),
                "D2P (Document to Production) v1 · Foto saja (3 per halaman)"
            ),
            (
                catalog::choice_id(v2_id, v2_tpl).as_str(),
                "D2P (Document to Production) v2 · Nama + tanggal"
            ),
            (
                catalog::choice_id(v3_id, v3_tpl).as_str(),
                "Capture D2P v3 · Ringkas"
            ),
        ]
    );

    db::table("doc_types")
        .filter(col("id").eq(v2_id))
        .update(values! { is_active: false })
        .await?;
    assert_eq!(catalog::list_choices().await?.len(), 2); // v1 and v3

    // A DOCX version whose only active template is Typst is not offered.
    let now = laravel::now();
    let docx_id: i64 = db::table("doc_types")
        .insert_get_id(
            values! {
                slug: "laporan",
                name: "Laporan",
                description: "",
                output_format: "docx",
                input_mode: "free",
                schema_json: "{}",
                is_active: true,
                family: "laporan",
                version: 1,
                created_at: now.clone(),
                updated_at: now,
            },
            "id",
        )
        .await?;
    let src = b"#import sys: inputs\n".to_vec();
    bot_handler::save_new_template(docx_id, "laporan.typ", "typst", "Typst saja", src.clone())
        .await?;
    assert_eq!(catalog::list_choices().await?.len(), 2); // v1 and v3

    // 26 active pairs: only the first 25 (ordered by family, version, label) are offered.
    for n in 1..=25 {
        let label = format!("L{n:02}");
        bot_handler::save_new_template(
            v1_id,
            &format!("{label}.typ"),
            "typst",
            &label,
            src.clone(),
        )
        .await?;
    }
    let choices = catalog::list_choices().await?;
    assert_eq!(choices.len(), 25);
    assert_eq!(
        choices[0].label,
        "D2P (Document to Production) v1 · Foto saja (3 per halaman)"
    );
    assert_eq!(choices[24].label, "D2P (Document to Production) v1 · L24");
    Ok(())
}

#[laravel::test]
async fn start_session_rejects_unavailable_choice(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let v2_id = doc_type_id_by_slug("d2p-v2").await?;
    let v1_docx = active_template_id(v1_id, "docx").await?;
    let v2_tpl = active_template_id(v2_id, "typst").await?;

    let unavailable = |o: &catalog::StartOutcome| matches!(o, catalog::StartOutcome::Unavailable);
    // Template of another version.
    assert!(unavailable(
        &catalog::start_session(ADMIN_KEY, v1_id, Some(v2_tpl)).await?
    ));
    // Template whose format doesn't match the version's output format.
    assert!(unavailable(
        &catalog::start_session(ADMIN_KEY, v1_id, Some(v1_docx)).await?
    ));
    // Unknown template and unknown version.
    assert!(unavailable(
        &catalog::start_session(ADMIN_KEY, v1_id, Some(999_999)).await?
    ));
    assert!(unavailable(
        &catalog::start_session(ADMIN_KEY, 999_999, None).await?
    ));
    // Inactive template.
    db::table("doc_templates")
        .filter(col("id").eq(v2_tpl))
        .update(values! { is_active: false })
        .await?;
    assert!(unavailable(
        &catalog::start_session(ADMIN_KEY, v2_id, Some(v2_tpl)).await?
    ));
    // Inactive version.
    db::table("doc_types")
        .filter(col("id").eq(v1_id))
        .update(values! { is_active: false })
        .await?;
    assert!(unavailable(
        &catalog::start_session(ADMIN_KEY, v1_id, None).await?
    ));
    assert_eq!(db::table("doc_sessions").count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn session_keeps_chosen_template(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let v2_id = doc_type_id_by_slug("d2p-v2").await?;
    let v2_tpl = active_template_id(v2_id, "typst").await?;

    // An older draft is cancelled when a new choice starts.
    let first = catalog::start_session(ADMIN_KEY, v1_id, None).await?;
    assert!(matches!(first, catalog::StartOutcome::Started { .. }));
    let first_id = latest_session().await?.id;

    let outcome = catalog::start_session(ADMIN_KEY, v2_id, Some(v2_tpl)).await?;
    let catalog::StartOutcome::Started {
        doc_type,
        status,
        step_key,
        ..
    } = outcome
    else {
        panic!("v2 choice should start a session");
    };
    assert_eq!(doc_type.id, v2_id);
    assert_eq!(status, "collecting_photos");
    assert_eq!(step_key, None);

    let session = latest_session().await?;
    assert_ne!(session.id, first_id);
    assert_eq!(session.doc_type_id, v2_id);
    assert_eq!(session.template_id, Some(v2_tpl));
    let first_status: Option<String> = db::table("doc_sessions")
        .filter(col("id").eq(first_id))
        .value("status")
        .await?;
    assert_eq!(first_status.as_deref(), Some("cancelled"));

    // A newer active template exists and the chosen one is deactivated: still the chosen one.
    let src = seeder::STARTER_D2P_TYPST.as_bytes().to_vec();
    bot_handler::save_new_template(v2_id, "lain.typ", "typst", "Lain", src).await?;
    db::table("doc_templates")
        .filter(col("id").eq(v2_tpl))
        .update(values! { is_active: false })
        .await?;

    let doc = generate_latest_session().await?;
    assert_eq!(doc.template_id, v2_tpl);
    assert!(doc.bytes.starts_with(b"%PDF"));
    assert!(doc.filename.starts_with("Capture D2P "), "{}", doc.filename);
    Ok(())
}

#[laravel::test]
async fn bot_generation_waits_for_a_render_slot(_app: Application) -> laravel::Result<()> {
    // Holding every render slot would refuse a preview running in parallel.
    let _serial = PREVIEW_TESTS.lock().await;
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    catalog::start_session(ADMIN_KEY, v1_id, None).await?;

    use app::services::render_limit;
    // Other tests' generations may hold a slot for a moment: wait for both.
    let mut slots = Vec::new();
    for _ in 0..render_limit::RENDER_SLOTS {
        slots.push(render_limit::acquire().await);
    }
    let done = std::sync::atomic::AtomicBool::new(false);
    let generate = async {
        let doc = generate_latest_session().await;
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        doc
    };
    let release = async {
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let waited = !done.load(std::sync::atomic::Ordering::SeqCst);
        drop(slots);
        waited
    };
    let (doc, waited) = tokio::join!(generate, release);
    assert!(waited, "generation rendered while every render slot was taken");
    assert!(doc?.bytes.starts_with(b"%PDF"));
    Ok(())
}

#[laravel::test]
async fn deleted_template_falls_back_to_newest_active(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let v2_id = doc_type_id_by_slug("d2p-v2").await?;
    let v2_tpl = active_template_id(v2_id, "typst").await?;

    catalog::start_session(ADMIN_KEY, v2_id, Some(v2_tpl)).await?;
    let src = seeder::STARTER_D2P_TYPST.as_bytes().to_vec();
    let (lain_id, _) =
        bot_handler::save_new_template(v2_id, "lain.typ", "typst", "Lain", src).await?;
    db::table("doc_templates")
        .filter(col("id").eq(v2_tpl))
        .delete()
        .await?;

    let doc = generate_latest_session().await?;
    assert_eq!(doc.template_id, lain_id);

    // Old session from before the migration: no template_id, newest active template.
    catalog::start_session(ADMIN_KEY, v1_id, None).await?;
    assert_eq!(latest_session().await?.template_id, None);
    let doc = generate_latest_session().await?;
    assert_eq!(doc.template_id, active_template_id(v1_id, "typst").await?);
    Ok(())
}

/// Signed-interaction payload from the admin user.
fn admin_interaction(kind: u8, data: Value) -> Value {
    json!({
        "id": "20",
        "application_id": "1583642823926882326",
        "type": kind,
        "token": "tok_menu",
        "channel_id": "999888777",
        "user": { "id": ADMIN_KEY, "username": "ardnoan" },
        "data": data
    })
}

fn select_choice(value: &str) -> Value {
    admin_interaction(
        3,
        json!({ "custom_id": "pilih_dokumen", "component_type": 3, "values": [value] }),
    )
}

fn content_of(resp: &TestResponse) -> String {
    resp.json()["data"]["content"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[laravel::test]
async fn start_shows_select_with_v1_and_v2(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v2_id = doc_type_id_by_slug("d2p-v2").await?;
    let v2_tpl = active_template_id(v2_id, "typst").await?;

    let resp =
        post_signed_interaction(&app, &admin_interaction(2, json!({ "name": "start" }))).await;
    resp.assert_ok();
    let body = resp.json();
    assert_eq!(body["type"], CALLBACK_CHANNEL_MESSAGE);
    assert_eq!(body["data"]["flags"], 64);
    let row = &body["data"]["components"][0];
    assert_eq!(row["type"], 1);
    let select = &row["components"][0];
    assert_eq!(select["type"], 3);
    assert_eq!(select["custom_id"], "pilih_dokumen");
    let options = select["options"].as_array().expect("options");
    assert_eq!(options.len(), 3, "{select}");
    for opt in options {
        assert!(
            opt["value"].as_str().unwrap().starts_with("pilih:"),
            "{opt}"
        );
    }
    assert_eq!(
        options[1]["value"].as_str().unwrap(),
        catalog::choice_id(v2_id, v2_tpl)
    );
    assert_eq!(
        options[1]["label"],
        "D2P (Document to Production) v2 · Nama + tanggal"
    );

    // No active version → the old text, no components.
    db::table("doc_types")
        .filter(col("family").eq("d2p"))
        .update(values! { is_active: false })
        .await?;
    let resp =
        post_signed_interaction(&app, &admin_interaction(2, json!({ "name": "start" }))).await;
    resp.assert_ok();
    assert!(content_of(&resp).starts_with("Belum ada tipe dokumen aktif"));
    assert!(resp.json()["data"].get("components").is_none());
    Ok(())
}

#[laravel::test]
async fn selecting_option_starts_session_with_template(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v2_id = doc_type_id_by_slug("d2p-v2").await?;
    let v2_tpl = active_template_id(v2_id, "typst").await?;
    let choice = catalog::choice_id(v2_id, v2_tpl);

    let resp = post_signed_interaction(&app, &select_choice(&choice)).await;
    resp.assert_ok();
    let body = resp.json();
    assert_eq!(body["type"], CALLBACK_CHANNEL_MESSAGE);
    assert_eq!(body["data"]["flags"], 64);
    let content = content_of(&resp);
    assert!(content.contains("v2 · Nama + tanggal"), "{content}");
    assert!(content.contains("unggah foto"), "{content}");
    assert_eq!(
        body["data"]["components"][0]["components"][0]["custom_id"],
        "create_doc#1"
    );
    let session = latest_session().await?;
    assert_eq!(session.doc_type_id, v2_id);
    assert_eq!(session.template_id, Some(v2_tpl));

    // The choice is gone since the menu was sent, or the value was tampered with.
    db::table("doc_templates")
        .filter(col("id").eq(v2_tpl))
        .update(values! { is_active: false })
        .await?;
    for value in [choice.as_str(), "pilih:x:1"] {
        let resp = post_signed_interaction(&app, &select_choice(value)).await;
        resp.assert_ok();
        assert_eq!(
            content_of(&resp),
            "Pilihan ini sudah tidak aktif. Jalankan /start lagi."
        );
        assert_eq!(resp.json()["data"]["flags"], 64);
    }
    assert_eq!(latest_session().await?.id, session.id);
    Ok(())
}

#[laravel::test]
async fn legacy_start_doc_button_still_works(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let click = admin_interaction(
        3,
        json!({ "custom_id": "start_doc:d2p", "component_type": 2 }),
    );

    let resp = post_signed_interaction(&app, &click).await;
    resp.assert_ok();
    assert_eq!(
        resp.json()["data"]["components"][0]["components"][0]["custom_id"],
        "create_doc"
    );
    let session = latest_session().await?;
    assert_eq!(session.doc_type_id, v1_id);
    assert_eq!(session.template_id, None);

    db::table("doc_types")
        .filter(col("id").eq(v1_id))
        .update(values! { is_active: false })
        .await?;
    let resp = post_signed_interaction(&app, &click).await;
    resp.assert_ok();
    assert_eq!(
        content_of(&resp),
        "Tipe dokumen tidak ditemukan atau nonaktif."
    );
    Ok(())
}

#[laravel::test]
async fn status_mentions_version_and_template(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v2_id = doc_type_id_by_slug("d2p-v2").await?;
    let v2_tpl = active_template_id(v2_id, "typst").await?;
    let status = admin_interaction(2, json!({ "name": "status" }));

    post_signed_interaction(&app, &select_choice(&catalog::choice_id(v2_id, v2_tpl)))
        .await
        .assert_ok();
    let resp = post_signed_interaction(&app, &status).await;
    resp.assert_ok();
    let content = content_of(&resp);
    assert!(content.contains("v2"), "{content}");
    assert!(content.contains("Nama + tanggal"), "{content}");

    // No pinned template (old button): the newest active template's label.
    let click = admin_interaction(
        3,
        json!({ "custom_id": "start_doc:d2p", "component_type": 2 }),
    );
    post_signed_interaction(&app, &click).await.assert_ok();
    assert_eq!(latest_session().await?.template_id, None);
    let resp = post_signed_interaction(&app, &status).await;
    let content = content_of(&resp);
    assert!(content.contains("v1"), "{content}");
    assert!(content.contains("Foto saja (3 per halaman)"), "{content}");
    Ok(())
}

#[laravel::test]
async fn later_step_prompts_keep_version_and_template(app: Application) -> laravel::Result<()> {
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
    let uat_id: i64 = db::table("doc_types")
        .insert_get_id(
            values! {
                slug: "uat-v2",
                name: "UAT Evidence",
                description: "",
                output_format: "pdf",
                input_mode: "guided",
                schema_json: schema_json,
                is_active: true,
                family: "uat",
                version: 2,
                created_at: now.clone(),
                updated_at: now,
            },
            "id",
        )
        .await?;
    let src = b"#import sys: inputs\n".to_vec();
    let (lama, _) =
        bot_handler::save_new_template(uat_id, "lama.typ", "typst", "Lama", src.clone()).await?;
    bot_handler::save_new_template(uat_id, "baru.typ", "typst", "Baru", src).await?;

    // Pinned to the older template, so the header must not fall back to the newest one.
    let header = "UAT Evidence v2 · Lama";
    let first =
        post_signed_interaction(&app, &select_choice(&catalog::choice_id(uat_id, lama))).await;
    let content = content_of(&first);
    assert!(content.contains(header), "{content}");

    let submit = admin_interaction(
        5,
        json!({
            "custom_id": "modal_field:project_name",
            "components": [{ "type": 1, "components": [{ "custom_id": "field_value", "value": "IBSS" }] }]
        }),
    );
    let button = |id: &str| admin_interaction(3, json!({ "custom_id": id, "component_type": 2 }));
    let steps = [
        ("submit", submit, "Catatan"),
        ("skip", button("skip_field"), "Pre-Check"),
        ("next", button("next_section"), "Approval"),
        ("prev", button("prev_section"), "Pre-Check"),
    ];
    for (step, payload, expected) in steps {
        let resp = post_signed_interaction(&app, &payload).await;
        resp.assert_ok();
        let content = content_of(&resp);
        assert!(content.contains(header), "{step}: {content}");
        assert!(content.contains(expected), "{step}: {content}");
    }

    // Old button: no pinned template → the newest active label.
    let resp = post_signed_interaction(&app, &button("start_doc:uat-v2")).await;
    let content = content_of(&resp);
    assert!(content.contains("UAT Evidence v2 · Baru"), "{content}");
    Ok(())
}

#[laravel::test]
async fn ephemeral_start_menu_is_replaced_after_choice(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v2_id = doc_type_id_by_slug("d2p-v2").await?;
    let v2_tpl = active_template_id(v2_id, "typst").await?;
    let choice = catalog::choice_id(v2_id, v2_tpl);

    // /start menu (ephemeral message): the step prompt replaces the menu.
    let mut pick = select_choice(&choice);
    pick["message"] = json!({ "id": "555", "flags": 64 });
    let resp = post_signed_interaction(&app, &pick).await;
    resp.assert_ok();
    let body = resp.json();
    assert_eq!(body["type"], 7, "{body}");
    assert!(content_of(&resp).contains("v2 · Nama + tanggal"), "{body}");
    assert_eq!(
        body["data"]["components"][0]["components"][0]["custom_id"],
        "create_doc#1"
    );

    // `!start` menu (normal channel message): a fresh ephemeral reply, the menu stays.
    let mut pick = select_choice(&choice);
    pick["message"] = json!({ "id": "556", "flags": 0 });
    let resp = post_signed_interaction(&app, &pick).await;
    let body = resp.json();
    assert_eq!(body["type"], CALLBACK_CHANNEL_MESSAGE, "{body}");
    assert_eq!(body["data"]["flags"], 64);

    // Unavailable choice on the ephemeral menu: an ephemeral error, the menu stays.
    let mut pick = select_choice("pilih:x:1");
    pick["message"] = json!({ "id": "557", "flags": 64 });
    let resp = post_signed_interaction(&app, &pick).await;
    let body = resp.json();
    assert_eq!(body["type"], CALLBACK_CHANNEL_MESSAGE, "{body}");
    assert_eq!(body["data"]["flags"], 64);
    Ok(())
}

// ==================== Single-use buttons: every click replaces its message ====================

/// Guided type with a required + optional field and two photo sections, plus a pinned template;
/// returns its `/start` choice value.
async fn guided_uat_choice(slug: &str) -> laravel::Result<String> {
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
    let id: i64 = db::table("doc_types")
        .insert_get_id(
            values! {
                slug: slug,
                name: "UAT Evidence",
                description: "",
                output_format: "pdf",
                input_mode: "guided",
                schema_json: schema_json,
                is_active: true,
                family: "uat",
                version: 1,
                created_at: now.clone(),
                updated_at: now,
            },
            "id",
        )
        .await?;
    let (tpl, _) = bot_handler::save_new_template(
        id,
        "uat.typ",
        "typst",
        "Uat",
        b"#import sys: inputs\n".to_vec(),
    )
    .await?;
    Ok(catalog::choice_id(id, tpl))
}

/// A component interaction coming from the bot's ephemeral message.
fn click(custom_id: &str) -> Value {
    let mut payload = admin_interaction(3, json!({ "custom_id": custom_id, "component_type": 2 }));
    payload["message"] = json!({ "id": "700", "flags": 64 });
    payload
}

/// Modal submit for `field_key`; `from_button` adds the message the modal was opened from.
fn modal_submit(field_key: &str, value: &str, from_button: bool) -> Value {
    let mut payload = admin_interaction(
        5,
        json!({
            "custom_id": format!("modal_field:{field_key}"),
            "components": [{ "type": 1, "components": [{ "custom_id": "field_value", "value": value }] }]
        }),
    );
    if from_button {
        payload["message"] = json!({ "id": "700", "flags": 64 });
    }
    payload
}

fn assert_replaces(step: &str, body: &Value, expected: &str) {
    assert_eq!(body["type"], 7, "{step}: {body}");
    assert!(body["data"].get("flags").is_none(), "{step}: {body}");
    assert!(body["data"]["components"].is_array(), "{step}: {body}");
    let content = body["data"]["content"].as_str().unwrap_or_default();
    assert!(content.contains(expected), "{step}: {content}");
}

fn assert_ephemeral_notice(step: &str, body: &Value) {
    assert_eq!(body["type"], CALLBACK_CHANNEL_MESSAGE, "{step}: {body}");
    assert_eq!(body["data"]["flags"], 64, "{step}: {body}");
}

#[laravel::test]
async fn component_buttons_replace_their_message(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let choice = guided_uat_choice("uat-single").await?;
    let mut pick = select_choice(&choice);
    pick["message"] = json!({ "id": "700", "flags": 64 });
    let body = post_signed_interaction(&app, &pick).await.json();
    assert_replaces("pick", &body, "Nama Project");

    // A required field can't be skipped: notice only, the prompt with "Isi" stays.
    let body = post_signed_interaction(&app, &click("skip_field"))
        .await
        .json();
    assert_ephemeral_notice("skip required", &body);
    assert_eq!(
        latest_session().await?.current_step_key.as_deref(),
        Some("project_name")
    );

    post_signed_interaction(&app, &modal_submit("project_name", "IBSS", true))
        .await
        .assert_ok();
    let steps = [
        ("skip", "skip_field", "Pre-Check"),
        ("next", "next_section", "Approval"),
        ("prev", "prev_section", "Pre-Check"),
        ("next again", "next_section", "Approval"),
    ];
    for (step, id, expected) in steps {
        let body = post_signed_interaction(&app, &click(id)).await.json();
        assert_replaces(step, &body, expected);
    }
    // Nothing past the last section: notice only, the prompt stays.
    let body = post_signed_interaction(&app, &click("next_section"))
        .await
        .json();
    assert_ephemeral_notice("next at end", &body);

    let body = post_signed_interaction(&app, &click("cancel_doc"))
        .await
        .json();
    assert_replaces("cancel", &body, "dibatalkan");
    assert_eq!(body["data"]["components"], json!([]), "{body}");

    // No active draft: every button answers with an ephemeral notice.
    for id in [
        "skip_field",
        "next_section",
        "prev_section",
        "cancel_doc",
        "create_doc",
        "open_field:notes",
        "tombol_asing",
    ] {
        let body = post_signed_interaction(&app, &click(id)).await.json();
        assert_ephemeral_notice(id, &body);
    }

    // Old `start_doc:` button replaces its message too; an unknown slug is a notice.
    let body = post_signed_interaction(&app, &click("start_doc:uat-single"))
        .await
        .json();
    assert_replaces("start_doc", &body, "Nama Project");
    let body = post_signed_interaction(&app, &click("start_doc:tidak-ada"))
        .await
        .json();
    assert_ephemeral_notice("start_doc unknown", &body);
    Ok(())
}

#[laravel::test]
async fn modal_submit_from_button_updates_message(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let choice = guided_uat_choice("uat-modal").await?;
    post_signed_interaction(&app, &select_choice(&choice))
        .await
        .assert_ok();

    // A required field left blank: notice only, the step does not move.
    for blank in ["", "   "] {
        let body = post_signed_interaction(&app, &modal_submit("project_name", blank, true))
            .await
            .json();
        assert_ephemeral_notice("blank required", &body);
    }
    assert_eq!(
        latest_session().await?.current_step_key.as_deref(),
        Some("project_name")
    );

    let body = post_signed_interaction(&app, &modal_submit("project_name", "IBSS", true))
        .await
        .json();
    assert_replaces("valid", &body, "Catatan");

    // An optional field may be left blank.
    let body = post_signed_interaction(&app, &modal_submit("notes", "", true))
        .await
        .json();
    assert_replaces("blank optional", &body, "Pre-Check");

    // A modal not opened from a message can't update one: a fresh ephemeral reply.
    let body = post_signed_interaction(&app, &modal_submit("notes", "x", false))
        .await
        .json();
    assert_ephemeral_notice("no source message", &body);

    let mut unknown = modal_submit("notes", "x", true);
    unknown["data"]["custom_id"] = json!("form_asing");
    let body = post_signed_interaction(&app, &unknown).await.json();
    assert_ephemeral_notice("unknown form", &body);
    Ok(())
}

#[laravel::test]
async fn create_doc_button_replaces_message_and_defers(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let settings = laravel::config()
        .section::<app::config::services::BotSettings>()
        .clone();
    let handle = |payload: Value| {
        let settings = settings.clone();
        async move {
            let interaction: DiscordInteraction = serde_json::from_value(payload).unwrap();
            bot_handler::handle_interaction(&settings, interaction).await
        }
    };

    post_signed_interaction(&app, &click("start_doc:d2p"))
        .await
        .assert_ok();
    // Not ready (no photo yet): notice only, the Create Doc button stays.
    let out = handle(click("create_doc")).await?;
    assert_ephemeral_notice("not ready", &out.response);
    assert!(out.deferred.is_none());

    let upload = admin_interaction(
        2,
        json!({
            "name": "upload",
            "options": [{ "name": "foto1", "type": 11, "value": "a1" }],
            "resolved": { "attachments": {
                "a1": { "id": "a1", "filename": "1.png", "url": "https://cdn.example.invalid/1.png", "content_type": "image/png" }
            } }
        }),
    );
    post_signed_interaction(&app, &upload).await.assert_ok();

    let out = handle(click("create_doc")).await?;
    assert_replaces("create_doc", &out.response, "Sedang menyusun dokumen");
    assert_eq!(out.response["data"]["components"], json!([]));
    // The job edits that same message (`@original` of the click) and posts the file publicly
    // below it, with "Coba lagi" on failure.
    assert!(matches!(
        out.deferred,
        Some(bot_handler::DeferredJob::CreateDoc {
            from_button: true,
            ..
        })
    ));
    // The callback never reached Discord: the draft goes back to collecting.
    bot_handler::abandon_deferred_job(out.deferred.unwrap()).await;

    // The `/create_doc` slash command keeps its deferred new message.
    let out = handle(admin_interaction(2, json!({ "name": "create_doc" }))).await?;
    assert_eq!(out.response["type"], CALLBACK_DEFERRED_CHANNEL_MESSAGE);
    assert!(
        out.response["data"].get("flags").is_none(),
        "{}",
        out.response
    );
    assert!(matches!(
        out.deferred,
        Some(bot_handler::DeferredJob::CreateDoc {
            from_button: false,
            ..
        })
    ));
    Ok(())
}

/// `/upload` of one photo for the admin's active draft.
async fn upload_one_photo(app: &Application) {
    upload_photo(app, "https://cdn.example.invalid/1.png").await;
}

async fn upload_photo(app: &Application, url: &str) {
    let upload = admin_interaction(
        2,
        json!({
            "name": "upload",
            "options": [{ "name": "foto1", "type": 11, "value": "a1" }],
            "resolved": { "attachments": {
                "a1": { "id": "a1", "filename": "1.png", "url": url, "content_type": "image/png" }
            } }
        }),
    );
    post_signed_interaction(app, &upload).await.assert_ok();
}

async fn handle_direct(payload: Value) -> laravel::Result<bot_handler::InteractionOutcome> {
    let settings = laravel::config()
        .section::<app::config::services::BotSettings>()
        .clone();
    let interaction: DiscordInteraction = serde_json::from_value(payload).unwrap();
    bot_handler::handle_interaction(&settings, interaction).await
}

#[laravel::test]
async fn create_doc_claims_the_draft_once(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    post_signed_interaction(&app, &click("start_doc:d2p"))
        .await
        .assert_ok();
    upload_one_photo(&app).await;
    let draft = latest_session().await?;

    let first = handle_direct(click("create_doc")).await?;
    assert_replaces("first", &first.response, "Sedang menyusun dokumen");
    let job = first.deferred.expect("first click starts the job");
    assert_eq!(latest_session().await?.status, "generating");

    // A second fast click, or `/create_doc`, while that job runs: refused, no second job.
    for (step, payload) in [
        ("second click", click("create_doc")),
        (
            "slash",
            admin_interaction(2, json!({ "name": "create_doc" })),
        ),
    ] {
        let out = handle_direct(payload).await?;
        assert_ephemeral_notice(step, &out.response);
        assert_eq!(
            out.response["data"]["content"], "Dokumen sedang disusun.",
            "{step}"
        );
        assert!(out.deferred.is_none(), "{step}");
    }

    // A job that can't finish releases the draft, so "Coba lagi" really starts again.
    bot_handler::abandon_deferred_job(job).await;
    let session = latest_session().await?;
    assert_eq!(session.id, draft.id);
    assert_eq!(session.status, draft.status);
    let retry = handle_direct(click("create_doc")).await?;
    assert_replaces("retry", &retry.response, "Sedang menyusun dokumen");
    assert!(retry.deferred.is_some());
    Ok(())
}

async fn insert_session(
    doc_type_id: i64,
    status: &str,
    step: Option<&str>,
) -> laravel::Result<i64> {
    let now = laravel::now();
    db::table("doc_sessions")
        .insert_get_id(
            values! {
                discord_user_id: ADMIN_KEY,
                doc_type_id: doc_type_id,
                status: status,
                current_step_key: step,
                fields_data: "{}",
                created_at: now.clone(),
                updated_at: now,
            },
            "id",
        )
        .await
}

async fn session_status(id: i64) -> laravel::Result<String> {
    let status: Option<String> = db::table("doc_sessions")
        .filter(col("id").eq(id))
        .value("status")
        .await?;
    Ok(status.expect("session"))
}

/// Pretend the draft was last touched `minutes` ago.
async fn age_session(id: i64, minutes: i64) -> laravel::Result<()> {
    use laravel::time::{Dates, ToSpan};
    db::table("doc_sessions")
        .filter(col("id").eq(id))
        .update(values! { updated_at: laravel::now().minus(minutes.minutes()) })
        .await?;
    Ok(())
}

#[laravel::test]
async fn startup_resets_stuck_generating_sessions(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    guided_uat_choice("uat").await?;
    let uat = doc_type_id_by_slug("uat").await?;
    let d2p = doc_type_id_by_slug("d2p").await?;
    // A deploy killed these jobs mid-generation; nothing will ever release them.
    let on_field = insert_session(uat, "generating", Some("project_name")).await?;
    let on_section = insert_session(uat, "generating", Some("pre_check")).await?;
    let free = insert_session(d2p, "generating", None).await?;
    let done = insert_session(d2p, "completed", None).await?;
    for id in [on_field, on_section, free] {
        age_session(id, 1).await?;
    }

    // Every console command boots the app and runs ensure_seeded (e.g. `bot:register` from a
    // laptop against the production DB while the server is generating), so it must not reset.
    seeder::ensure_seeded().await?;
    assert_eq!(session_status(on_field).await?, "generating");

    // Only `bot:seed`, which the deploy runs before the server starts, resets stuck drafts.
    seeder::reset_stuck_generating_sessions().await?;

    assert_eq!(session_status(on_field).await?, "collecting_fields");
    assert_eq!(session_status(on_section).await?, "collecting_photos");
    assert_eq!(session_status(free).await?, "collecting_photos");
    assert_eq!(session_status(done).await?, "completed");
    use laravel::time::{Dates, ToSpan};
    let touched = db::table("doc_sessions")
        .filter(
            col("id").is_in([on_field, on_section, free])
                & col("updated_at").gt(laravel::now().minus(30.seconds())),
        )
        .count()
        .await?;
    assert_eq!(touched, 3);
    Ok(())
}

#[laravel::test]
async fn stale_generating_draft_can_be_claimed_again(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    post_signed_interaction(&app, &click("start_doc:d2p"))
        .await
        .assert_ok();
    upload_one_photo(&app).await;
    let draft = latest_session().await?;
    // The job's process died: the draft stays `generating` and is never released.
    let first = handle_direct(click("create_doc")).await?;
    assert!(first.deferred.is_some());
    drop(first);

    // A job that may still be running keeps its claim.
    age_session(draft.id, 14).await?;
    let out = handle_direct(click("create_doc")).await?;
    assert_ephemeral_notice("fresh claim", &out.response);
    assert_eq!(out.response["data"]["content"], "Dokumen sedang disusun.");
    assert!(out.deferred.is_none());

    // After 15 minutes it can be claimed again.
    age_session(draft.id, 16).await?;
    let out = handle_direct(click("create_doc")).await?;
    assert_replaces("stale claim", &out.response, "Sedang menyusun dokumen");
    assert!(out.deferred.is_some());
    assert_eq!(session_status(draft.id).await?, "generating");

    // That claim is fresh again, so a second click waits for it.
    let again = handle_direct(admin_interaction(2, json!({ "name": "create_doc" }))).await?;
    assert_eq!(again.response["data"]["content"], "Dokumen sedang disusun.");
    assert!(again.deferred.is_none());

    // Its job can still give the draft back.
    bot_handler::abandon_deferred_job(out.deferred.unwrap()).await;
    assert_eq!(session_status(draft.id).await?, draft.status);
    Ok(())
}

#[laravel::test]
async fn retry_button_targets_its_own_draft(app: Application) -> laravel::Result<()> {
    const INACTIVE: &str = "Draft ini sudah tidak aktif. Jalankan /start lagi.";
    seeder::ensure_seeded().await?;
    post_signed_interaction(&app, &click("start_doc:d2p"))
        .await
        .assert_ok();
    upload_one_photo(&app).await;
    let first = latest_session().await?;

    // "Coba lagi" of this draft claims exactly this draft.
    let retry = handle_direct(click(&format!("create_doc:{}", first.id))).await?;
    assert_replaces("retry", &retry.response, "Sedang menyusun dokumen");
    assert!(matches!(
        retry.deferred,
        Some(bot_handler::DeferredJob::CreateDoc {
            from_button: true,
            ..
        })
    ));
    assert_eq!(session_status(first.id).await?, "generating");
    bot_handler::abandon_deferred_job(retry.deferred.unwrap()).await;

    // A new `/start` replaced that draft: its old "Coba lagi" must not build the new one.
    post_signed_interaction(&app, &click("start_doc:d2p"))
        .await
        .assert_ok();
    upload_one_photo(&app).await;
    let second = latest_session().await?;
    assert_ne!(second.id, first.id);
    let stale = handle_direct(click(&format!("create_doc:{}", first.id))).await?;
    assert_ephemeral_notice("old draft", &stale.response);
    assert_eq!(stale.response["data"]["content"], INACTIVE);
    assert!(stale.deferred.is_none());
    assert_eq!(session_status(second.id).await?, second.status);

    // Another user's draft, an unknown id or a broken id: refused the same way.
    let now = laravel::now();
    db::table("discord_users")
        .insert(values! {
            discord_user_id: "424242424242",
            username: "teman",
            full_name: "Teman",
            role: "user",
            is_allowed: true,
            created_at: now.clone(),
            updated_at: now,
        })
        .await?;
    let mut other = click(&format!("create_doc:{}", second.id));
    other["user"] = json!({ "id": "424242424242", "username": "teman" });
    for (step, payload) in [
        ("other user", other),
        ("unknown id", click("create_doc:999999")),
        ("broken id", click("create_doc:abc")),
    ] {
        let out = handle_direct(payload).await?;
        assert_ephemeral_notice(step, &out.response);
        assert_eq!(out.response["data"]["content"], INACTIVE, "{step}");
        assert!(out.deferred.is_none(), "{step}");
    }
    assert_eq!(session_status(second.id).await?, second.status);

    // The step's own Create Doc button keeps working on the active draft.
    let plain = handle_direct(click("create_doc")).await?;
    assert_replaces("plain", &plain.response, "Sedang menyusun dokumen");
    assert_eq!(session_status(second.id).await?, "generating");
    Ok(())
}

/// A component interaction coming from a public channel message (`!status`, Gateway prompts).
fn public_click(custom_id: &str) -> Value {
    let mut payload = click(custom_id);
    payload["message"] = json!({ "id": "800", "flags": 0 });
    payload
}

/// The next step as a fresh ephemeral message, leaving the public message untouched.
fn assert_ephemeral_step(step: &str, body: &Value, expected: &str) {
    assert_ephemeral_notice(step, body);
    assert!(body["data"]["components"].is_array(), "{step}: {body}");
    let content = content_of_body(body);
    assert!(content.contains(expected), "{step}: {content}");
}

fn content_of_body(body: &Value) -> &str {
    body["data"]["content"].as_str().unwrap_or_default()
}

#[laravel::test]
async fn public_messages_are_never_replaced(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let choice = guided_uat_choice("uat-public").await?;
    post_signed_interaction(&app, &select_choice(&choice))
        .await
        .assert_ok();

    let mut submit = modal_submit("project_name", "IBSS", true);
    submit["message"] = json!({ "id": "800", "flags": 0 });
    let body = post_signed_interaction(&app, &submit).await.json();
    assert_ephemeral_step("modal", &body, "Catatan");

    let steps = [
        ("skip", "skip_field", "Pre-Check"),
        ("next", "next_section", "Approval"),
        ("prev", "prev_section", "Pre-Check"),
        ("start_doc", "start_doc:uat-public", "Nama Project"),
    ];
    for (step, id, expected) in steps {
        let body = post_signed_interaction(&app, &public_click(id))
            .await
            .json();
        assert_ephemeral_step(step, &body, expected);
    }

    let body = post_signed_interaction(&app, &public_click("cancel_doc"))
        .await
        .json();
    assert_ephemeral_notice("cancel", &body);
    assert!(content_of_body(&body).contains("dibatalkan"), "{body}");

    // Create Doc from a public message: an ephemeral "pending" message the job then edits.
    post_signed_interaction(&app, &public_click("start_doc:d2p"))
        .await
        .assert_ok();
    upload_one_photo(&app).await;
    let out = handle_direct(public_click("create_doc")).await?;
    assert_ephemeral_notice("create_doc", &out.response);
    assert!(
        content_of_body(&out.response).contains("Sedang menyusun dokumen"),
        "{}",
        out.response
    );
    assert!(matches!(
        out.deferred,
        Some(bot_handler::DeferredJob::CreateDoc {
            from_button: true,
            ..
        })
    ));
    Ok(())
}

#[laravel::test]
async fn stale_step_buttons_are_refused(app: Application) -> laravel::Result<()> {
    const STALE: &str = "Langkah ini sudah lewat. Lanjutkan dari pesan terbaru.";
    seeder::ensure_seeded().await?;
    let choice = guided_uat_choice("uat-stale").await?;
    post_signed_interaction(&app, &select_choice(&choice))
        .await
        .assert_ok();
    let body = post_signed_interaction(&app, &modal_submit("project_name", "IBSS", true))
        .await
        .json();
    assert_replaces("submit", &body, "Catatan");
    // The skip button names the field it skips.
    assert_eq!(
        body["data"]["components"][0]["components"][1]["custom_id"], "skip_field:notes",
        "{body}"
    );

    // Buttons and modals left over from the project_name step.
    let stale = [
        ("modal again", modal_submit("project_name", "LAIN", true)),
        ("open old field", click("open_field:project_name")),
        ("skip old field", click("skip_field:project_name")),
    ];
    for (step, payload) in stale {
        let body = post_signed_interaction(&app, &payload).await.json();
        assert_ephemeral_notice(step, &body);
        assert_eq!(body["data"]["content"], STALE, "{step}");
    }
    let session = latest_session().await?;
    assert_eq!(session.current_step_key.as_deref(), Some("notes"));
    assert!(
        session.fields_data.contains("IBSS"),
        "{}",
        session.fields_data
    );

    let body = post_signed_interaction(&app, &click("skip_field:notes"))
        .await
        .json();
    assert_replaces("skip current", &body, "Pre-Check");

    // Now on a photo step: no field button applies any more.
    let stale = [
        ("open field", click("open_field:notes")),
        ("modal field", modal_submit("notes", "x", true)),
        ("legacy skip", click("skip_field")),
        ("keyed skip", click("skip_field:notes")),
    ];
    for (step, payload) in stale {
        let body = post_signed_interaction(&app, &payload).await.json();
        assert_ephemeral_notice(step, &body);
        assert_eq!(body["data"]["content"], STALE, "{step}");
    }
    let session = latest_session().await?;
    assert_eq!(session.current_step_key.as_deref(), Some("pre_check"));
    assert!(
        !session.fields_data.contains("\"x\""),
        "{}",
        session.fields_data
    );
    Ok(())
}

// ==================== Task 5: admin versions, labels, filename pattern ====================

fn admin_session() -> Value {
    json!({ "admin_authed": true })
}

fn flash_error_of(resp: &TestResponse) -> String {
    resp.session("flash_error")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[derive(db::FromRow)]
struct VersionInfo {
    id: i64,
    slug: String,
    is_active: bool,
}

async fn version_row(family: &str, version: i32) -> laravel::Result<Option<VersionInfo>> {
    db::table("doc_types")
        .select(["id", "slug", "is_active"])
        .filter(col("family").eq(family) & col("version").eq(version))
        .first()
        .await
}

async fn template_active(template_id: i64) -> laravel::Result<bool> {
    let active: Option<bool> = db::table("doc_templates")
        .filter(col("id").eq(template_id))
        .value("is_active")
        .await?;
    Ok(active.unwrap_or_else(|| panic!("template {template_id} missing")))
}

async fn template_label(template_id: i64) -> laravel::Result<Option<String>> {
    db::table("doc_templates")
        .filter(col("id").eq(template_id))
        .value("label")
        .await
}

async fn stored_schema(doc_type_id: i64) -> laravel::Result<app::domain::schema::DocSchema> {
    let json: Option<String> = db::table("doc_types")
        .filter(col("id").eq(doc_type_id))
        .value("schema_json")
        .await?;
    Ok(app::domain::schema::DocSchema::from_json(&json.expect("schema")).expect("valid schema"))
}

#[laravel::test]
async fn new_version_clones_inactive_with_templates(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v2_id = doc_type_id_by_slug("d2p-v2").await?;
    let v2_tpl = active_template_id(v2_id, "typst").await?;
    let v2_bytes: Option<Vec<u8>> = db::table("doc_templates")
        .filter(col("id").eq(v2_tpl))
        .value("content_bytes")
        .await?;

    let resp = app
        .post(&format!("/admin/doc-types/{v2_id}/new-version"))
        .with_session(admin_session())
        .await;
    let newest_copy = version_row("d2p", 4).await?.expect("d2p v4");
    resp.assert_redirect_to(&format!("/admin/doc-types/{}", newest_copy.id));
    assert_eq!(newest_copy.slug, "d2p-v4");
    assert!(!newest_copy.is_active, "a new version starts inactive");
    assert_eq!(active_labels(newest_copy.id, "typst").await?, vec!["Nama + tanggal"]);
    let v3_bytes: Option<Vec<u8>> = db::table("doc_templates")
        .filter(col("doc_type_id").eq(newest_copy.id))
        .value("content_bytes")
        .await?;
    assert_eq!(v3_bytes, v2_bytes);
    // The source version is untouched.
    assert_eq!(active_labels(v2_id, "typst").await?, vec!["Nama + tanggal"]);

    // Second quick click: the next number, not a clash.
    app.post(&format!("/admin/doc-types/{v2_id}/new-version"))
        .with_session(admin_session())
        .await
        .assert_redirect();
    let newer = version_row("d2p", 5).await?.expect("d2p v5");
    assert_eq!(newer.slug, "d2p-v5");
    assert!(!newer.is_active);
    Ok(())
}

#[laravel::test]
async fn new_version_clash_flashes_error(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    // Another family already owns slug `d2p-v4`.
    let now = laravel::now();
    db::table("doc_types")
        .insert(values! {
            slug: "d2p-v4",
            name: "Lain",
            description: "",
            output_format: "pdf",
            input_mode: "free",
            schema_json: "{}",
            is_active: true,
            family: "lain",
            version: 1,
            created_at: now.clone(),
            updated_at: now,
        })
        .await?;
    let before = db::table("doc_types").count().await?;
    let templates_before = db::table("doc_templates").count().await?;

    let resp = app
        .post(&format!("/admin/doc-types/{v1_id}/new-version"))
        .with_session(admin_session())
        .await;
    resp.assert_redirect_to("/admin/doc-types");
    let error = flash_error_of(&resp);
    assert!(error.contains("sudah dipakai"), "{error}");
    assert_eq!(db::table("doc_types").count().await?, before);
    assert_eq!(db::table("doc_templates").count().await?, templates_before);
    Ok(())
}

#[laravel::test]
async fn template_toggle_is_independent(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let foto = active_template_id(v1_id, "typst").await?;
    let (lain, _) = bot_handler::save_new_template(
        v1_id,
        "lain.typ",
        "typst",
        "Lain",
        b"#import sys: inputs\n".to_vec(),
    )
    .await?;
    assert!(template_active(foto).await? && template_active(lain).await?);

    app.post(&format!("/admin/templates/{lain}/toggle"))
        .with_session(admin_session())
        .await
        .assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert!(!template_active(lain).await?);
    assert!(
        template_active(foto).await?,
        "the other template stays active"
    );

    app.post(&format!("/admin/templates/{lain}/toggle"))
        .with_session(admin_session())
        .await;
    assert!(template_active(lain).await? && template_active(foto).await?);

    // The old activate route toggles too, without touching other templates.
    app.post(&format!("/admin/templates/{foto}/activate"))
        .with_session(admin_session())
        .await
        .assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert!(!template_active(foto).await?);
    assert!(template_active(lain).await?);
    Ok(())
}

#[laravel::test]
async fn template_labels_from_admin(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let foto = active_template_id(v1_id, "typst").await?;

    // Upload form is prefilled with the newest active template label of the output format.
    let page = app
        .get(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .await;
    page.assert_ok()
        .assert_view_has("upload_label", "Foto saja (3 per halaman)");

    // Same label: replaces that template.
    app.post(&format!("/admin/doc-types/{v1_id}/templates"))
        .with_session(admin_session())
        .attach(
            "template_file",
            laravel::http::client::Attachment::from_data(
                b"#import sys: inputs\n".to_vec(),
                "baru.typ",
            ),
        )
        .form(&[("label", "Foto saja (3 per halaman)"), ("sync_format", "1")])
        .await
        .assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert!(!template_active(foto).await?);
    assert_eq!(
        active_labels(v1_id, "typst").await?,
        vec!["Foto saja (3 per halaman)"]
    );

    // Empty label: the filename without extension, as an additional template.
    app.post(&format!("/admin/doc-types/{v1_id}/templates"))
        .with_session(admin_session())
        .attach(
            "template_file",
            laravel::http::client::Attachment::from_data(
                b"#import sys: inputs\n".to_vec(),
                "laporan.typ",
            ),
        )
        .form(&[("label", "  ")])
        .await
        .assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert_eq!(
        active_labels(v1_id, "typst").await?,
        vec!["Foto saja (3 per halaman)", "laporan"]
    );

    // Rename a template; an empty label falls back to its filename.
    let laporan = active_template_id(v1_id, "typst").await?;
    app.post(&format!("/admin/templates/{laporan}/label"))
        .with_session(admin_session())
        .form(&[("label", "Laporan harian")])
        .await
        .assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert_eq!(
        template_label(laporan).await?.as_deref(),
        Some("Laporan harian")
    );
    app.post(&format!("/admin/templates/{laporan}/label"))
        .with_session(admin_session())
        .form(&[("label", "")])
        .await;
    assert_eq!(template_label(laporan).await?.as_deref(), Some("laporan"));
    Ok(())
}

#[laravel::test]
async fn inline_editor_edits_chosen_template(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let v2_id = doc_type_id_by_slug("d2p-v2").await?;
    let foto = active_template_id(v1_id, "typst").await?;
    let (lain, _) = bot_handler::save_new_template(
        v1_id,
        "lain.typ",
        "typst",
        "Lain",
        b"// sumber lain\n#import sys: inputs\n".to_vec(),
    )
    .await?;

    let page = app
        .get(&format!("/admin/doc-types/{v1_id}?template={lain}"))
        .with_session(admin_session())
        .await;
    page.assert_ok()
        .assert_view_has("editor_template_id", lain)
        .assert_view_has("editor_label", "Lain")
        .assert_see("// sumber lain");

    let lain_str = lain.to_string();
    app.post(&format!("/admin/doc-types/{v1_id}/templates/typst"))
        .with_session(admin_session())
        .form(&[
            ("template_id", lain_str.as_str()),
            ("label", "Lain"),
            ("filename", "lain.typ"),
            ("typst_source", "// lain v2\n#import sys: inputs\n"),
        ])
        .await
        .assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert!(
        !template_active(lain).await?,
        "same label replaces the edited template"
    );
    assert!(template_active(foto).await?, "other labels are untouched");
    assert_eq!(
        active_labels(v1_id, "typst").await?,
        vec!["Foto saja (3 per halaman)", "Lain"]
    );

    // A template of another version is refused.
    let v2_tpl = active_template_id(v2_id, "typst").await?.to_string();
    let resp = app
        .post(&format!("/admin/doc-types/{v1_id}/templates/typst"))
        .with_session(admin_session())
        .form(&[
            ("template_id", v2_tpl.as_str()),
            ("label", "Curian"),
            ("filename", "x.typ"),
            ("typst_source", "#import sys: inputs\n"),
        ])
        .await;
    resp.assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert!(!flash_error_of(&resp).is_empty());
    assert!(
        !active_labels(v1_id, "typst")
            .await?
            .contains(&"Curian".to_string())
    );
    Ok(())
}

#[laravel::test]
async fn filename_pattern_saved_and_previewed(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let url = format!("/admin/doc-types/{v1_id}/filename");

    app.post(&url)
        .with_session(admin_session())
        .form(&[("filename_template", "{slug}-{pembuat}-{tanggal}")])
        .await
        .assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert_eq!(
        stored_schema(v1_id).await?.filename_template.as_deref(),
        Some("{slug}-{pembuat}-{tanggal}")
    );

    let page = app
        .get(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .await;
    page.assert_ok();
    let example = page
        .view_data("filename_example")
        .and_then(Value::as_str)
        .expect("filename_example")
        .to_string();
    assert!(example.starts_with("d2p-Nama-Pembuat-"), "{example}");
    assert!(example.ends_with(".pdf"), "{example}");
    // The script that shows the name while typing works with the same values.
    let live: Value = page
        .view_data("filename_live")
        .and_then(Value::as_str)
        .map(|json| serde_json::from_str(json).expect("JSON"))
        .expect("filename_live");
    for name in app::domain::schema::RESERVED_FIELD_KEYS {
        assert!(live["samples"][name].is_string(), "{name} missing: {live}");
    }
    assert_eq!(live["ext"], "pdf");
    page.assert_see(&example)
        .assert_see("{tanggal}")
        .assert_see("{versi}");

    // Unknown placeholders are refused and listed; the old pattern stays.
    let resp = app
        .post(&url)
        .with_session(admin_session())
        .form(&[("filename_template", "{slug}-{tangal}-{x_y}")])
        .await;
    resp.assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    let error = flash_error_of(&resp);
    assert!(
        error.contains("{tangal}") && error.contains("{x_y}"),
        "{error}"
    );
    assert_eq!(
        stored_schema(v1_id).await?.filename_template.as_deref(),
        Some("{slug}-{pembuat}-{tanggal}")
    );

    // Empty resets to the default.
    app.post(&url)
        .with_session(admin_session())
        .form(&[("filename_template", "  ")])
        .await
        .assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert_eq!(
        stored_schema(v1_id).await?.filename_template.as_deref(),
        Some(app::domain::schema::DEFAULT_FILENAME_TEMPLATE)
    );

    // Field keys of this version are allowed.
    let guided = r#"{"fields":[{"key":"project_name","label":"Nama Project"}]}"#;
    db::table("doc_types")
        .filter(col("id").eq(v1_id))
        .update(values! { schema_json: guided })
        .await?;
    app.post(&url)
        .with_session(admin_session())
        .form(&[("filename_template", "{slug}-{project_name}-{date}")])
        .await;
    assert_eq!(
        stored_schema(v1_id).await?.filename_template.as_deref(),
        Some("{slug}-{project_name}-{date}")
    );
    let schema = stored_schema(v1_id).await?;
    assert_eq!(schema.fields.len(), 1, "fields are kept");
    Ok(())
}

#[laravel::test]
async fn doc_types_index_groups_versions(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let page = app
        .get("/admin/doc-types")
        .with_session(admin_session())
        .await;
    page.assert_ok()
        .assert_see("v1")
        .assert_see("v2")
        .assert_see("Buat versi baru")
        .assert_see("/new-version");
    let families = page.view_data("families").expect("families");
    assert_eq!(families.as_array().map(Vec::len), Some(1), "{families}");
    assert_eq!(families[0]["family"], "d2p");
    let versions = families[0]["versions"].as_array().expect("versions");
    assert_eq!(versions.len(), 3);
    assert_eq!(versions[2]["version"], 3);
    assert_eq!(versions[0]["version"], 1);
    assert_eq!(versions[1]["version"], 2);
    assert_eq!(versions[1]["active_templates"], 1);
    // v1 (PDF) also has an active docx template; only typst counts, like /start.
    assert_eq!(versions[0]["active_templates"], 1);
    Ok(())
}

// ==================== Review fixes: label invariant, counts, filename validation ====================

fn flash_ok_of(resp: &TestResponse) -> String {
    resp.session("flash_ok")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[laravel::test]
async fn activating_template_deactivates_same_label(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let foto = active_template_id(v1_id, "typst").await?;
    let (lain, _) = bot_handler::save_new_template(
        v1_id,
        "lain.typ",
        "typst",
        "Lain",
        b"#import sys: inputs\n".to_vec(),
    )
    .await?;
    // A newer template with the same label replaces `foto`.
    let (baru, _) = bot_handler::save_new_template(
        v1_id,
        "baru.typ",
        "typst",
        "Foto saja (3 per halaman)",
        b"#import sys: inputs\n".to_vec(),
    )
    .await?;
    assert!(!template_active(foto).await? && template_active(baru).await?);

    // Re-activating `foto` turns off the other active template with its label, and only that one.
    app.post(&format!("/admin/templates/{foto}/toggle"))
        .with_session(admin_session())
        .await
        .assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert!(template_active(foto).await?);
    assert!(!template_active(baru).await?, "same label is deactivated");
    assert!(template_active(lain).await?, "other labels stay active");

    // The old activate route keeps the same invariant.
    app.post(&format!("/admin/templates/{foto}/toggle"))
        .with_session(admin_session())
        .await;
    app.post(&format!("/admin/templates/{baru}/activate"))
        .with_session(admin_session())
        .await
        .assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert!(template_active(baru).await? && !template_active(foto).await?);
    assert_eq!(
        active_labels(v1_id, "typst").await?,
        vec!["Lain", "Foto saja (3 per halaman)"]
    );
    Ok(())
}

#[laravel::test]
async fn label_rename_rejects_active_duplicate(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let foto = active_template_id(v1_id, "typst").await?;
    let (lain, _) = bot_handler::save_new_template(
        v1_id,
        "lain.typ",
        "typst",
        "Lain",
        b"#import sys: inputs\n".to_vec(),
    )
    .await?;

    let resp = app
        .post(&format!("/admin/templates/{lain}/label"))
        .with_session(admin_session())
        .form(&[("label", "Foto saja (3 per halaman)")])
        .await;
    resp.assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    let error = flash_error_of(&resp);
    assert!(error.contains("Foto saja (3 per halaman)"), "{error}");
    assert_eq!(template_label(lain).await?.as_deref(), Some("Lain"));
    assert!(template_active(foto).await? && template_active(lain).await?);

    // Keeping its own label is not a clash.
    let resp = app
        .post(&format!("/admin/templates/{foto}/label"))
        .with_session(admin_session())
        .form(&[("label", "Foto saja (3 per halaman)")])
        .await;
    assert!(flash_error_of(&resp).is_empty());

    // The docx template of the same version is another format: no clash.
    let docx = active_template_id(v1_id, "docx").await?;
    let resp = app
        .post(&format!("/admin/templates/{docx}/label"))
        .with_session(admin_session())
        .form(&[("label", "Lain")])
        .await;
    assert!(flash_error_of(&resp).is_empty());
    assert_eq!(template_label(docx).await?.as_deref(), Some("Lain"));
    Ok(())
}

#[laravel::test]
async fn deactivating_last_template_warns_about_start(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let foto = active_template_id(v1_id, "typst").await?;
    let docx = active_template_id(v1_id, "docx").await?;
    let warning = "Versi ini tidak lagi muncul di /start karena tidak punya template aktif.";

    // A docx template of a PDF version: the typst one still serves /start.
    let resp = app
        .post(&format!("/admin/templates/{docx}/toggle"))
        .with_session(admin_session())
        .await;
    assert!(
        !flash_ok_of(&resp).contains(warning),
        "{}",
        flash_ok_of(&resp)
    );

    // The last active typst template of an active PDF version: allowed, with a warning.
    let resp = app
        .post(&format!("/admin/templates/{foto}/toggle"))
        .with_session(admin_session())
        .await;
    resp.assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert!(!template_active(foto).await?);
    let ok = flash_ok_of(&resp);
    assert!(ok.contains("dinonaktifkan") && ok.contains(warning), "{ok}");

    // An inactive version is not on /start anyway: no warning.
    app.post(&format!("/admin/templates/{foto}/toggle"))
        .with_session(admin_session())
        .await;
    db::table("doc_types")
        .filter(col("id").eq(v1_id))
        .update(values! { is_active: false })
        .await?;
    let resp = app
        .post(&format!("/admin/templates/{foto}/toggle"))
        .with_session(admin_session())
        .await;
    assert!(!template_active(foto).await?);
    assert!(
        !flash_ok_of(&resp).contains(warning),
        "{}",
        flash_ok_of(&resp)
    );
    Ok(())
}

fn update_form(schema_text: &str) -> Vec<(&'static str, String)> {
    vec![
        ("name", "D2P".to_string()),
        ("description", String::new()),
        ("output_format", "pdf".to_string()),
        ("input_mode", "free".to_string()),
        ("schema_text", schema_text.to_string()),
    ]
}

#[laravel::test]
async fn schema_form_validates_filename_pattern(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    app.post(&format!("/admin/doc-types/{v1_id}/filename"))
        .with_session(admin_session())
        .form(&[("filename_template", "{slug}-{pembuat}-{tanggal}")])
        .await
        .assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    let before: Option<String> = db::table("doc_types")
        .filter(col("id").eq(v1_id))
        .value("schema_json")
        .await?;

    // Unknown placeholder in the YAML form: refused with the filename form wording.
    let resp = app
        .post(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .form(&update_form(
            "fields: []\nfilename_template: \"{slug}-{tangal}\"\n",
        ))
        .await;
    resp.assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    let error = flash_error_of(&resp);
    assert!(
        error.contains("Placeholder tidak dikenal: {tangal}") && error.contains("Pola lama"),
        "{error}"
    );
    let after: Option<String> = db::table("doc_types")
        .filter(col("id").eq(v1_id))
        .value("schema_json")
        .await?;
    assert_eq!(after, before, "stored schema kept");

    // Same check on create.
    let resp = app
        .post("/admin/doc-types")
        .with_session(admin_session())
        .form(&[
            ("slug", "pola-salah"),
            ("name", "Pola salah"),
            ("description", ""),
            ("output_format", "pdf"),
            ("input_mode", "free"),
            ("schema_text", "filename_template: \"{slug}-{x_y}\"\n"),
        ])
        .await;
    resp.assert_redirect_to("/admin/doc-types");
    assert!(flash_error_of(&resp).contains("{x_y}"));
    assert!(
        !db::table("doc_types")
            .filter(col("slug").eq("pola-salah"))
            .exists()
            .await?
    );
    Ok(())
}

#[laravel::test]
async fn schema_form_keeps_filename_pattern_when_omitted(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    app.post(&format!("/admin/doc-types/{v1_id}/filename"))
        .with_session(admin_session())
        .form(&[("filename_template", "{slug}-{pembuat}-{tanggal}")])
        .await;

    // YAML without the key keeps the stored pattern, other changes are saved.
    let guided = "fields:\n  - key: project_name\n    label: Nama Project\n";
    let resp = app
        .post(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .form(&update_form(guided))
        .await;
    resp.assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert!(
        flash_error_of(&resp).is_empty(),
        "{}",
        flash_error_of(&resp)
    );
    let schema = stored_schema(v1_id).await?;
    assert_eq!(schema.fields.len(), 1);
    assert_eq!(
        schema.filename_template.as_deref(),
        Some("{slug}-{pembuat}-{tanggal}")
    );

    // YAML with the key changes it, field keys included.
    app.post(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .form(&update_form(&format!(
            "{guided}filename_template: \"{{slug}}-{{project_name}}\"\n"
        )))
        .await;
    assert_eq!(
        stored_schema(v1_id).await?.filename_template.as_deref(),
        Some("{slug}-{project_name}")
    );

    // The filename form changes only the pattern of the current schema.
    app.post(&format!("/admin/doc-types/{v1_id}/filename"))
        .with_session(admin_session())
        .form(&[("filename_template", "{project_name}-{tanggal}")])
        .await;
    let schema = stored_schema(v1_id).await?;
    assert_eq!(schema.fields.len(), 1, "fields kept");
    assert_eq!(
        schema.filename_template.as_deref(),
        Some("{project_name}-{tanggal}")
    );
    Ok(())
}

#[laravel::test]
async fn label_and_filename_pattern_length_limits(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let foto = active_template_id(v1_id, "typst").await?;

    // Label: 101 chars refused, 100 multibyte chars (200 bytes) accepted.
    let long_label = "a".repeat(101);
    let resp = app
        .post(&format!("/admin/templates/{foto}/label"))
        .with_session(admin_session())
        .form(&[("label", long_label.as_str())])
        .await;
    resp.assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert!(
        flash_error_of(&resp).contains("100"),
        "{}",
        flash_error_of(&resp)
    );
    assert_eq!(
        template_label(foto).await?.as_deref(),
        Some("Foto saja (3 per halaman)")
    );
    let wide_label = "é".repeat(100);
    let resp = app
        .post(&format!("/admin/templates/{foto}/label"))
        .with_session(admin_session())
        .form(&[("label", wide_label.as_str())])
        .await;
    assert!(
        flash_error_of(&resp).is_empty(),
        "{}",
        flash_error_of(&resp)
    );
    assert_eq!(template_label(foto).await?, Some(wide_label));

    // Upload with an over-long label: nothing stored.
    let templates_before = db::table("doc_templates").count().await?;
    let resp = app
        .post(&format!("/admin/doc-types/{v1_id}/templates"))
        .with_session(admin_session())
        .attach(
            "template_file",
            laravel::http::client::Attachment::from_data(
                b"#import sys: inputs\n".to_vec(),
                "baru.typ",
            ),
        )
        .form(&[("label", long_label.as_str())])
        .await;
    assert!(
        flash_error_of(&resp).contains("100"),
        "{}",
        flash_error_of(&resp)
    );
    assert_eq!(db::table("doc_templates").count().await?, templates_before);

    // Filename pattern: 201 chars refused (both forms), 200 multibyte chars accepted.
    let url = format!("/admin/doc-types/{v1_id}/filename");
    app.post(&url)
        .with_session(admin_session())
        .form(&[("filename_template", "{slug}-{tanggal}")])
        .await;
    let long_pattern = "x".repeat(201);
    let resp = app
        .post(&url)
        .with_session(admin_session())
        .form(&[("filename_template", long_pattern.as_str())])
        .await;
    assert!(
        flash_error_of(&resp).contains("200"),
        "{}",
        flash_error_of(&resp)
    );
    assert_eq!(
        stored_schema(v1_id).await?.filename_template.as_deref(),
        Some("{slug}-{tanggal}")
    );
    let resp = app
        .post(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .form(&update_form(&format!(
            "filename_template: \"{long_pattern}\"\n"
        )))
        .await;
    assert!(
        flash_error_of(&resp).contains("200"),
        "{}",
        flash_error_of(&resp)
    );
    assert_eq!(
        stored_schema(v1_id).await?.filename_template.as_deref(),
        Some("{slug}-{tanggal}")
    );
    let wide_pattern = "é".repeat(200);
    let resp = app
        .post(&url)
        .with_session(admin_session())
        .form(&[("filename_template", wide_pattern.as_str())])
        .await;
    assert!(
        flash_error_of(&resp).is_empty(),
        "{}",
        flash_error_of(&resp)
    );
    assert_eq!(
        stored_schema(v1_id).await?.filename_template,
        Some(wide_pattern)
    );
    Ok(())
}

// ==================== Admin RPG UI: doc type pages ====================

/// Text inside `<textarea id="{id}" ...>…</textarea>` of a rendered page.
fn textarea_content(html: &str, id: &str) -> String {
    let start = html
        .find(&format!("id=\"{id}\""))
        .unwrap_or_else(|| panic!("textarea #{id} missing"));
    let open_end = start + html[start..].find('>').expect("textarea tag end") + 1;
    let close = open_end + html[open_end..].find("</textarea>").expect("textarea close");
    html[open_end..close].to_string()
}

#[laravel::test]
async fn edit_yaml_hides_filename_template(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    app.post(&format!("/admin/doc-types/{v1_id}/filename"))
        .with_session(admin_session())
        .form(&[("filename_template", "{slug}-{pembuat}-{tanggal}")])
        .await
        .assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));

    let page = app
        .get(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .await;
    page.assert_ok();
    let yaml = page
        .view_data("schema_yaml")
        .and_then(Value::as_str)
        .expect("schema_yaml")
        .to_string();
    assert!(!yaml.contains("filename_template"), "{yaml}");
    assert!(yaml.contains("image_rules"), "{yaml}");
    let html = page.text();
    let textarea = textarea_content(&html, "schema_text");
    assert!(!textarea.contains("filename_template"), "{textarea}");
    // The pattern lives in its own panel.
    assert!(
        html.contains("value=\"{slug}-{pembuat}-{tanggal}\""),
        "pattern input missing"
    );
    // Panels in the planned order, with the slots for later tasks.
    let order = [
        "id=\"versi\"",
        "id=\"templates\"",
        "id=\"editor\"",
        "id=\"fields-editor\"",
        "id=\"filename\"",
        "id=\"preview-panel\"",
        "id=\"advanced\"",
    ];
    let positions: Vec<usize> = order
        .iter()
        .map(|m| html.find(m).unwrap_or_else(|| panic!("{m} missing")))
        .collect();
    assert!(positions.windows(2).all(|w| w[0] < w[1]), "{positions:?}");

    // Saving the shown YAML (no filename_template) keeps the stored pattern.
    let resp = app
        .post(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .form(&update_form(&yaml))
        .await;
    assert!(flash_error_of(&resp).is_empty(), "{}", flash_error_of(&resp));
    assert_eq!(
        stored_schema(v1_id).await?.filename_template.as_deref(),
        Some("{slug}-{pembuat}-{tanggal}")
    );
    Ok(())
}

#[laravel::test]
async fn edit_page_renders_edge_versions(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let now = laravel::now();
    // No family, no templates.
    let bare_id: i64 = db::table("doc_types")
        .insert_get_id(
            values! {
                slug: "tanpa-keluarga",
                name: "Tanpa Keluarga",
                description: Option::<String>::None,
                output_format: "docx",
                input_mode: "guided",
                schema_json: "{}",
                is_active: false,
                family: Option::<String>::None,
                version: 1,
                created_at: now.clone(),
                updated_at: now.clone(),
            },
            "id",
        )
        .await?;
    // Templates whose label is NULL.
    let null_label_id: i64 = db::table("doc_types")
        .insert_get_id(
            values! {
                slug: "label-null",
                name: "Label Null",
                description: "x",
                output_format: "pdf",
                input_mode: "free",
                schema_json: "{}",
                is_active: true,
                family: Option::<String>::None,
                version: 1,
                created_at: now.clone(),
                updated_at: now.clone(),
            },
            "id",
        )
        .await?;
    for (filename, format) in [("lama.typ", "typst"), ("lama.docx", "docx")] {
        db::table("doc_templates")
            .insert(values! {
                doc_type_id: null_label_id,
                version: 1,
                filename: filename,
                format: format,
                content_bytes: b"#import sys: inputs\n".to_vec(),
                is_active: true,
                label: Option::<String>::None,
                created_at: now.clone(),
                updated_at: now.clone(),
            })
            .await?;
    }

    for id in [bare_id, null_label_id] {
        let page = app
            .get(&format!("/admin/doc-types/{id}"))
            .with_session(admin_session())
            .await;
        page.assert_ok();
        let html = page.text();
        assert!(html.contains("id=\"fields-editor\""), "doc type {id}");
        assert!(html.contains("id=\"preview-panel\""), "doc type {id}");
    }
    let bare = app
        .get(&format!("/admin/doc-types/{bare_id}"))
        .with_session(admin_session())
        .await;
    bare.assert_see("tanpa-keluarga").assert_see("Belum ada template");
    app.get(&format!("/admin/doc-types/{null_label_id}"))
        .with_session(admin_session())
        .await
        .assert_see("lama.typ")
        .assert_see("value=\"lama\"");

    let list = app
        .get("/admin/doc-types")
        .with_session(admin_session())
        .await;
    list.assert_ok()
        .assert_see(&format!("/admin/doc-types/{bare_id}#preview-panel"))
        .assert_see(&format!("/admin/doc-types/{null_label_id}#preview-panel"))
        .assert_see("tanpa-keluarga");
    Ok(())
}

// ==================== Admin RPG UI: review follow-ups ====================

/// Stored schema of `doc_type_id` as raw JSON.
async fn stored_schema_value(doc_type_id: i64) -> laravel::Result<Value> {
    let json: Option<String> = db::table("doc_types")
        .filter(col("id").eq(doc_type_id))
        .value("schema_json")
        .await?;
    Ok(serde_json::from_str(&json.expect("schema")).expect("schema json"))
}

async fn set_schema_json(doc_type_id: i64, schema_json: &str) -> laravel::Result<()> {
    db::table("doc_types")
        .filter(col("id").eq(doc_type_id))
        .update(values! { schema_json: schema_json })
        .await?;
    Ok(())
}

#[laravel::test]
async fn shown_yaml_round_trips_whole_schema(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let full = json!({
        "fields": [
            { "key": "lokasi", "label": "Lokasi", "required": true, "placeholder": "Gedung A" },
            { "key": "catatan", "label": "Catatan", "required": false, "placeholder": null }
        ],
        "photo_sections": [
            { "key": "sebelum", "label": "Sebelum", "min_photos": 2, "description": "Kondisi awal" }
        ],
        "image_rules": { "max_width_px": 1600, "jpeg_quality": 70, "max_photos_per_doc": 12 },
        "filename_template": "{slug}-{lokasi}-{tanggal}"
    });
    set_schema_json(v1_id, &full.to_string()).await?;

    let page = app
        .get(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .await;
    page.assert_ok();
    let yaml = page
        .view_data("schema_yaml")
        .and_then(Value::as_str)
        .expect("schema_yaml")
        .to_string();
    assert!(!yaml.contains("filename_template"), "{yaml}");

    let resp = app
        .post(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .form(&update_form(&yaml))
        .await;
    assert!(flash_error_of(&resp).is_empty(), "{}", flash_error_of(&resp));
    assert_eq!(stored_schema_value(v1_id).await?, full);
    Ok(())
}

#[laravel::test]
async fn unparsable_stored_schema_keeps_filename_pattern(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    // An object that `DocSchema::from_json` refuses (invalid field key), with a pattern.
    set_schema_json(
        v1_id,
        r#"{"fields":[{"key":"Kunci Rusak","label":"X"}],"filename_template":"{slug}-rusak-{tanggal}"}"#,
    )
    .await?;

    let page = app
        .get(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .await;
    page.assert_ok();
    let textarea = textarea_content(&page.text(), "schema_text");
    assert!(!textarea.contains("filename_template"), "{textarea}");

    let resp = app
        .post(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .form(&update_form("fields:\n  - key: catatan\n    label: Catatan\n"))
        .await;
    assert!(flash_error_of(&resp).is_empty(), "{}", flash_error_of(&resp));
    assert_eq!(
        stored_schema(v1_id).await?.filename_template.as_deref(),
        Some("{slug}-rusak-{tanggal}")
    );
    Ok(())
}

#[laravel::test]
async fn advanced_link_opens_details(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let html = app
        .get(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .await
        .text();
    // The link targets the <details> itself, and a script opens it for #advanced.
    assert!(html.contains("<details class=\"advanced\" id=\"advanced-details\""), "details id");
    assert!(html.contains("href=\"#advanced\""), "link");
    assert!(html.contains("hashchange"), "hash script");
    Ok(())
}

// ==================== Admin RPG UI: field editor + JSON replies ====================

const NO_ACTIVE_TEMPLATE_WARNING: &str =
    "Versi ini tidak lagi muncul di /start karena tidak punya template aktif.";

/// Schema as the editor script sends it: JSON built from the rows.
fn editor_schema_json() -> String {
    json!({
        "fields": [
            { "key": "lokasi", "label": "Lokasi", "required": true, "placeholder": "Gedung A" },
            { "key": "catatan", "label": "Catatan", "required": false, "placeholder": null }
        ],
        "photo_sections": [
            { "key": "sebelum", "label": "Sebelum", "min_photos": 1, "description": null }
        ],
        "image_rules": { "max_width_px": 1600, "jpeg_quality": 80, "max_photos_per_doc": 20 }
    })
    .to_string()
}

#[laravel::test]
async fn json_update_returns_422_with_message(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let before = stored_schema_value(v1_id).await?;
    let reserved = json!({ "fields": [{ "key": "tanggal", "label": "Tanggal" }] }).to_string();

    let resp = app
        .post(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .header("Accept", "application/json")
        .form(&update_form(&reserved))
        .await;
    resp.assert_status(422);
    let error = resp.json()["error"].as_str().unwrap_or_default().to_string();
    assert!(error.contains("tanggal_kerja"), "{error}");
    // The page stays as it is: nothing flashed for a later page.
    assert!(flash_error_of(&resp).is_empty(), "{}", flash_error_of(&resp));
    assert_eq!(stored_schema_value(v1_id).await?, before);
    Ok(())
}

#[laravel::test]
async fn json_update_saves_fields_and_sections(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    app.post(&format!("/admin/doc-types/{v1_id}/filename"))
        .with_session(admin_session())
        .form(&[("filename_template", "{slug}-{pembuat}-{tanggal}")])
        .await;

    let resp = app
        .post(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .header("Accept", "application/json")
        .form(&update_form(&editor_schema_json()))
        .await;
    resp.assert_status(200);
    assert_eq!(
        resp.json()["redirect"],
        json!(format!("/admin/doc-types/{v1_id}"))
    );
    assert!(flash_ok_of(&resp).contains("Isian tersimpan"), "{}", flash_ok_of(&resp));
    let schema = stored_schema(v1_id).await?;
    let keys: Vec<&str> = schema.fields.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(keys, ["lokasi", "catatan"]);
    assert!(schema.fields[0].required);
    assert_eq!(schema.fields[0].placeholder.as_deref(), Some("Gedung A"));
    assert_eq!(schema.photo_sections.len(), 1);
    assert_eq!(schema.photo_sections[0].min_photos, 1);
    assert_eq!(schema.image_rules.max_width_px, 1600);
    assert_eq!(
        schema.filename_template.as_deref(),
        Some("{slug}-{pembuat}-{tanggal}")
    );
    Ok(())
}

#[laravel::test]
async fn json_create_returns_redirect(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let form = |slug: &str, schema: &str| {
        vec![
            ("slug", slug.to_string()),
            ("name", "Berita Acara".to_string()),
            ("description", String::new()),
            ("output_format", "pdf".to_string()),
            ("input_mode", "guided".to_string()),
            ("schema_text", schema.to_string()),
        ]
    };

    let resp = app
        .post("/admin/doc-types")
        .with_session(admin_session())
        .header("Accept", "application/json")
        .form(&form("berita-json", &editor_schema_json()))
        .await;
    resp.assert_status(200);
    let id = doc_type_id_by_slug("berita-json").await?;
    assert_eq!(resp.json()["redirect"], json!(format!("/admin/doc-types/{id}")));
    assert_eq!(stored_schema(id).await?.fields.len(), 2);

    // Taken slug and reserved key: 422 with the message, nothing created.
    let resp = app
        .post("/admin/doc-types")
        .with_session(admin_session())
        .header("Accept", "application/json")
        .form(&form("d2p", ""))
        .await;
    resp.assert_status(422);
    assert!(resp.json()["error"].as_str().unwrap_or_default().contains("sudah terdaftar"));
    let reserved = json!({ "fields": [{ "key": "jam", "label": "Jam" }] }).to_string();
    let resp = app
        .post("/admin/doc-types")
        .with_session(admin_session())
        .header("Accept", "application/json")
        .form(&form("kunci-jam", &reserved))
        .await;
    resp.assert_status(422);
    assert!(resp.json()["error"].as_str().unwrap_or_default().contains("jam_kerja"));
    assert!(flash_error_of(&resp).is_empty());
    assert!(
        !db::table("doc_types")
            .filter(col("slug").eq("kunci-jam"))
            .exists()
            .await?
    );
    Ok(())
}

#[laravel::test]
async fn form_update_without_json_still_redirects(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let resp = app
        .post(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .form(&update_form(&editor_schema_json()))
        .await;
    resp.assert_redirect_to(&format!("/admin/doc-types/{v1_id}"));
    assert!(flash_ok_of(&resp).contains("Isian tersimpan"), "{}", flash_ok_of(&resp));
    assert_eq!(stored_schema(v1_id).await?.fields.len(), 2);

    let resp = app
        .post("/admin/doc-types")
        .with_session(admin_session())
        .form(&[
            ("slug", "d2p"),
            ("name", "D2P"),
            ("description", ""),
            ("output_format", "pdf"),
            ("input_mode", "free"),
            ("schema_text", ""),
        ])
        .await;
    resp.assert_redirect_to("/admin/doc-types/new");
    assert!(flash_error_of(&resp).contains("sudah terdaftar"));
    Ok(())
}

#[laravel::test]
async fn changing_format_without_matching_template_warns(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v2_id = doc_type_id_by_slug("d2p-v2").await?;
    db::table("doc_types")
        .filter(col("id").eq(v2_id))
        .update(values! { is_active: true })
        .await?;
    let mut form = update_form("fields: []\n");

    // Same format: no warning.
    let resp = app
        .post(&format!("/admin/doc-types/{v2_id}"))
        .with_session(admin_session())
        .form(&form)
        .await;
    assert!(!flash_ok_of(&resp).contains(NO_ACTIVE_TEMPLATE_WARNING), "{}", flash_ok_of(&resp));

    // v2 only has a Typst template: switching to DOCX saves, with the /start warning.
    form[2].1 = "docx".to_string();
    let resp = app
        .post(&format!("/admin/doc-types/{v2_id}"))
        .with_session(admin_session())
        .form(&form)
        .await;
    resp.assert_redirect_to(&format!("/admin/doc-types/{v2_id}"));
    let ok = flash_ok_of(&resp);
    assert!(ok.contains("Isian tersimpan") && ok.contains(NO_ACTIVE_TEMPLATE_WARNING), "{ok}");
    let format: Option<String> = db::table("doc_types")
        .filter(col("id").eq(v2_id))
        .value("output_format")
        .await?;
    assert_eq!(format.as_deref(), Some("docx"));

    // Back to PDF, where the Typst template is: no warning.
    form[2].1 = "pdf".to_string();
    let resp = app
        .post(&format!("/admin/doc-types/{v2_id}"))
        .with_session(admin_session())
        .form(&form)
        .await;
    assert!(!flash_ok_of(&resp).contains(NO_ACTIVE_TEMPLATE_WARNING), "{}", flash_ok_of(&resp));
    Ok(())
}

/// Text between the end of the opening tag that contains `marker` and the next `close`.
fn element_text<'a>(html: &'a str, marker: &str, close: &str) -> &'a str {
    let start = html.find(marker).unwrap_or_else(|| panic!("{marker} missing"));
    let open_end = start + html[start..].find('>').expect("tag end") + 1;
    let end = open_end + html[open_end..].find(close).expect("close tag");
    &html[open_end..end]
}

/// Value of attribute `name="…"` in `html`, with the HTML entities autoescape writes decoded.
fn attribute_value(html: &str, name: &str) -> String {
    let marker = format!("{name}=\"");
    let start = html.find(&marker).unwrap_or_else(|| panic!("{name} missing")) + marker.len();
    let end = start + html[start..].find('"').expect("attribute end");
    html[start..end]
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[laravel::test]
async fn edit_page_embeds_editor_data_safely(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let nasty = "</script><b>tebal</b> & 'kutip'";
    let schema = json!({
        "fields": [{ "key": "judul", "label": nasty, "required": true, "placeholder": "<i>" }],
        "photo_sections": [{ "key": "foto", "label": "Foto", "min_photos": 2, "description": "a&b" }],
        "image_rules": { "max_width_px": 1500, "jpeg_quality": 75, "max_photos_per_doc": 10 },
        "filename_template": "{slug}-{tanggal}"
    });
    set_schema_json(v1_id, &schema.to_string()).await?;

    let page = app
        .get(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .await;
    page.assert_ok();
    let html = page.text();
    assert!(!html.contains("</script><b>"), "label broke out of the script element");
    let data: Value = serde_json::from_str(element_text(
        &html,
        "<script type=\"application/json\" id=\"schema-data\"",
        "</script>",
    ))
    .expect("schema-data is JSON");
    assert_eq!(data["fields"][0]["label"], json!(nasty));
    assert_eq!(data["fields"][0]["placeholder"], json!("<i>"));
    assert_eq!(data["photo_sections"][0]["min_photos"], json!(2));
    assert_eq!(data["image_rules"]["jpeg_quality"], json!(75));
    assert!(data.get("filename_template").is_none(), "{data}");
    // The row editor holds name, format, mode, and description too.
    let editor = element_text(&html, "id=\"fields-form\"", "</form>");
    for name in ["name", "output_format", "input_mode", "description"] {
        assert!(editor.contains(&format!("name=\"{name}\"")), "{name} missing in editor");
    }

    // Upload labels per template format.
    let labels: Value = serde_json::from_str(&attribute_value(&html, "data-upload-labels"))
        .expect("upload labels JSON");
    assert!(labels["typst"].is_string() && labels["docx"].is_string(), "{labels}");
    Ok(())
}

#[laravel::test]
async fn editor_data_is_null_for_unreadable_schema(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    set_schema_json(v1_id, r#"{"fields":[{"key":"Kunci Rusak","label":"X"}]}"#).await?;
    let page = app
        .get(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .await;
    page.assert_ok();
    let html = page.text();
    let data = element_text(
        &html,
        "<script type=\"application/json\" id=\"schema-data\"",
        "</script>",
    );
    assert_eq!(data.trim(), "null");

    // The new page starts the editor from an empty schema with default image rules.
    let html = app
        .get("/admin/doc-types/new")
        .with_session(admin_session())
        .await
        .text();
    let data: Value = serde_json::from_str(element_text(
        &html,
        "<script type=\"application/json\" id=\"schema-data\"",
        "</script>",
    ))
    .expect("schema-data is JSON");
    assert_eq!(data["fields"], json!([]));
    assert_eq!(data["image_rules"]["max_width_px"], json!(1280));
    Ok(())
}

// ==================== Task 4: preview dokumen ====================

/// Preview tests share the global "one preview at a time" lock, so they run one by one.
static PREVIEW_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn preview_form(template_id: i64, extra: &[(&'static str, &str)]) -> Vec<(&'static str, String)> {
    let mut form = vec![("template_id", template_id.to_string())];
    form.extend(extra.iter().map(|(k, v)| (*k, v.to_string())));
    form
}

fn preview_error_of(resp: &TestResponse) -> String {
    resp.json()["error"].as_str().unwrap_or_default().to_string()
}

/// Fixed folder for preview children that must run next to a known file.
fn preview_child_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("docbot-preview-child");
    std::fs::create_dir_all(&dir).expect("preview child folder");
    dir
}

/// Run preview tests one by one, rendering with the real app binary: previews render in a child
/// process of `current_exe()`, and this test binary is not the app.
async fn preview_serial() -> tokio::sync::MutexGuard<'static, ()> {
    let guard = PREVIEW_TESTS.lock().await;
    preview::set_child_program(env!("CARGO_BIN_EXE_discord-doc-bot"), None);
    preview::set_timeout_for_tests(None);
    preview::set_memory_limit_for_tests(None);
    guard
}

fn typst_preview(source: &str, photos: usize) -> preview::PreviewRequest {
    preview::PreviewRequest {
        doc_type: app::services::doc_service::DocTypeRow {
            id: 1,
            slug: "d2p-v2".into(),
            name: "D2P".into(),
            description: None,
            output_format: "pdf".into(),
            input_mode: "free".into(),
            schema_json: "{}".into(),
            is_active: true,
            family: Some("d2p".into()),
            version: 2,
        },
        schema: app::domain::schema::DocSchema::default(),
        template_label: "Standar".into(),
        template: preview::PreviewTemplate::Typst(source.into()),
        photos,
    }
}

/// [`preview::render_preview`], waiting while other tests' generations hold every render slot.
async fn render_typst_preview(source: &str, photos: usize) -> Result<Vec<u8>, preview::PreviewError> {
    for _ in 0..600 {
        match preview::render_preview(typst_preview(source, photos)).await {
            Err(preview::PreviewError::RenderBusy) => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            other => return other.map(|(bytes, _, _)| bytes),
        }
    }
    panic!("render slots stayed busy");
}

/// POST a preview. Bot generations in parallel tests can briefly take every shared render slot;
/// wait for one instead of failing on that 429.
async fn post_preview(app: &Application, url: &str, form: Vec<(&'static str, String)>) -> TestResponse {
    post_preview_timed(app, url, form).await.0
}

/// [`post_preview`], with how long the answered request took. Waiting for a slot is not counted.
async fn post_preview_timed(
    app: &Application,
    url: &str,
    form: Vec<(&'static str, String)>,
) -> (TestResponse, std::time::Duration) {
    for _ in 0..600 {
        let started = std::time::Instant::now();
        let resp = app.post(url).with_session(admin_session()).form(&form).await;
        if resp.status() == 429 && preview_error_of(&resp) == preview::RENDER_BUSY_MESSAGE {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            continue;
        }
        return (resp, started.elapsed());
    }
    panic!("render slots stayed busy");
}

/// Rows of every table a preview could touch, to prove it writes none of them.
async fn preview_table_counts() -> laravel::Result<Vec<u64>> {
    let mut counts = Vec::new();
    for table in ["generation_logs", "doc_sessions", "session_photos", "doc_templates", "doc_types"] {
        counts.push(db::table(table).count().await? as u64);
    }
    Ok(counts)
}

#[laravel::test]
async fn preview_returns_pdf_from_stored_schema(app: Application) -> laravel::Result<()> {
    let _serial = preview_serial().await;
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let tpl = active_template_id(v1_id, "typst").await?;
    let schema_before = stored_schema_value(v1_id).await?;
    let counts_before = preview_table_counts().await?;

    let url = format!("/admin/doc-types/{v1_id}/preview");
    let resp = post_preview(&app, &url, preview_form(tpl, &[("photos", "4")])).await;
    resp.assert_status(200);
    assert_eq!(resp.header("content-type"), Some("application/pdf"));
    let disposition = resp.header("content-disposition").unwrap_or_default();
    assert!(disposition.starts_with("inline"), "{disposition}");
    assert!(resp.bytes().starts_with(b"%PDF"), "not a PDF");
    let name = resp.header("x-doc-filename").unwrap_or_default().to_string();
    assert!(name.starts_with("Capture D2P ") && name.ends_with(".pdf"), "{name}");

    // Default photo count works too, and nothing was written anywhere.
    post_preview(&app, &url, preview_form(tpl, &[])).await.assert_status(200);
    assert_eq!(preview_table_counts().await?, counts_before);
    assert_eq!(stored_schema_value(v1_id).await?, schema_before);

    // Admin only.
    app.post(&format!("/admin/doc-types/{v1_id}/preview"))
        .form(&preview_form(tpl, &[]))
        .await
        .assert_redirect_to("/admin/login");
    Ok(())
}

#[laravel::test]
async fn preview_rejects_bad_input(app: Application) -> laravel::Result<()> {
    let _serial = preview_serial().await;
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let v2_id = doc_type_id_by_slug("d2p-v2").await?;
    let tpl = active_template_id(v1_id, "typst").await?;
    let other_tpl = active_template_id(v2_id, "typst").await?;
    let url = format!("/admin/doc-types/{v1_id}/preview");
    let post = |form: Vec<(&'static str, String)>| {
        app.post(&url).with_session(admin_session()).form(&form)
    };

    let resp = post(vec![("photos", "3".to_string())]).await;
    resp.assert_status(422);
    assert!(preview_error_of(&resp).contains("template"), "{}", preview_error_of(&resp));

    let resp = post(preview_form(other_tpl, &[])).await;
    resp.assert_status(422);
    assert!(preview_error_of(&resp).contains("versi ini"), "{}", preview_error_of(&resp));

    for photos in ["0", "7", "dua"] {
        let resp = post(preview_form(tpl, &[("photos", photos)])).await;
        resp.assert_status(422);
        assert!(preview_error_of(&resp).contains("1 sampai 6"), "{photos}: {}", preview_error_of(&resp));
    }

    let big = "x".repeat(200 * 1024 + 1);
    let resp = post(preview_form(tpl, &[("template_source", big.as_str())])).await;
    resp.assert_status(422);
    assert!(preview_error_of(&resp).contains("200 KB"), "{}", preview_error_of(&resp));
    let resp = post(preview_form(tpl, &[("schema_text", big.as_str())])).await;
    resp.assert_status(422);
    assert!(preview_error_of(&resp).contains("200 KB"), "{}", preview_error_of(&resp));

    let resp = post(preview_form(tpl, &[("schema_text", r#"{"fields":[{"key":"Bad Key","label":"X"}]}"#)])).await;
    resp.assert_status(422);
    assert!(!preview_error_of(&resp).is_empty());
    Ok(())
}

#[laravel::test]
async fn preview_uses_unsaved_schema_and_source(app: Application) -> laravel::Result<()> {
    let _serial = preview_serial().await;
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let tpl = active_template_id(v1_id, "typst").await?;
    // A stored pattern that names a field only the unsaved schema has.
    set_schema_json(v1_id, r#"{"fields":[],"filename_template":"{slug}-{project_name}"}"#).await?;
    let schema_before = stored_schema_value(v1_id).await?;
    let source_before: Option<Vec<u8>> = db::table("doc_templates")
        .filter(col("id").eq(tpl))
        .value("content_bytes")
        .await?;
    let schema_text = json!({
        "fields": [{ "key": "project_name", "label": "Nama Proyek" }],
        "photo_sections": [
            { "key": "a", "label": "Bagian A", "min_photos": 2 },
            { "key": "b", "label": "Bagian B", "min_photos": 1 }
        ],
        "image_rules": { "max_width_px": 1280, "jpeg_quality": 80, "max_photos_per_doc": 20 }
    })
    .to_string();
    let url = format!("/admin/doc-types/{v1_id}/preview");

    // Broken Typst: 422 with Typst's message, not a 500.
    let resp = post_preview(
        &app,
        &url,
        preview_form(
            tpl,
            &[("schema_text", schema_text.as_str()), ("template_source", "#fungsi_tidak_ada()")],
        ),
    )
    .await;
    resp.assert_status(422);
    let error = preview_error_of(&resp);
    assert!(error.contains("fungsi_tidak_ada"), "{error}");
    assert!(error.chars().count() <= 1200, "{}", error.chars().count());

    // The lock was released after the failed render; the unsaved schema and source are used.
    let source = r#"#let inputs = sys.inputs
#set page(width: 10cm, height: auto)
#assert.eq(inputs.fields.project_name, "Contoh Nama Proyek")
#assert.eq(inputs.generated_by, "Nama Pembuat")
#assert.eq(inputs.creator.username, "username")
#assert.eq(inputs.creator.role, "admin")
#assert.eq(inputs.photos.len(), 4)
#assert.eq(inputs.sections.map(s => s.photos.len()), (3, 1))
#assert.eq(inputs.photos.first().width, 800)
#inputs.fields.project_name
"#;
    let resp = post_preview(
        &app,
        &url,
        preview_form(
            tpl,
            &[("schema_text", schema_text.as_str()), ("template_source", source), ("photos", "4")],
        ),
    )
    .await;
    resp.assert_status(200);
    assert!(resp.bytes().starts_with(b"%PDF"));
    // Unsaved fields with the stored filename pattern.
    assert_eq!(resp.header("x-doc-filename"), Some("d2p-Contoh-Nama-Proyek.pdf"));

    // Nothing saved: neither the schema nor the template.
    assert_eq!(stored_schema_value(v1_id).await?, schema_before);
    let source_after: Option<Vec<u8>> = db::table("doc_templates")
        .filter(col("id").eq(tpl))
        .value("content_bytes")
        .await?;
    assert_eq!(source_after, source_before);
    Ok(())
}

#[laravel::test]
async fn preview_docx_is_attachment(app: Application) -> laravel::Result<()> {
    let _serial = preview_serial().await;
    seeder::ensure_seeded().await?;
    let v2_id = doc_type_id_by_slug("d2p-v2").await?;
    let typst_tpl = active_template_id(v2_id, "typst").await?;
    db::table("doc_types")
        .filter(col("id").eq(v2_id))
        .update(values! { output_format: "docx" })
        .await?;
    let docx = app::services::docx_gen::build_starter_docx().expect("starter docx");
    let (docx_tpl, _) =
        bot_handler::save_new_template(v2_id, "d2p.docx", "docx", "Word", docx).await?;
    let url = format!("/admin/doc-types/{v2_id}/preview");

    let resp = post_preview(&app, &url, preview_form(docx_tpl, &[("photos", "2")])).await;
    resp.assert_status(200);
    let disposition = resp.header("content-disposition").unwrap_or_default();
    assert!(disposition.starts_with("attachment"), "{disposition}");
    assert!(resp.bytes().starts_with(b"PK"), "not a ZIP");
    let name = resp.header("x-doc-filename").unwrap_or_default();
    assert!(name.ends_with(".docx"), "{name}");

    // A Typst template does not match a DOCX version, and Word has no editor source.
    let resp = app
        .post(&url)
        .with_session(admin_session())
        .form(&preview_form(typst_tpl, &[]))
        .await;
    resp.assert_status(422);
    assert!(preview_error_of(&resp).contains("format"), "{}", preview_error_of(&resp));
    let resp = app
        .post(&url)
        .with_session(admin_session())
        .form(&preview_form(docx_tpl, &[("template_source", "#lorem(5)")]))
        .await;
    resp.assert_status(422);
    assert!(preview_error_of(&resp).contains("Typst"), "{}", preview_error_of(&resp));
    Ok(())
}

#[laravel::test]
async fn preview_rejects_when_busy(app: Application) -> laravel::Result<()> {
    let _serial = preview_serial().await;
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let tpl = active_template_id(v1_id, "typst").await?;
    let url = format!("/admin/doc-types/{v1_id}/preview");

    let held = app::services::preview::try_hold_lock().expect("lock free at start");
    let resp = app
        .post(&url)
        .with_session(admin_session())
        .form(&preview_form(tpl, &[]))
        .await;
    resp.assert_status(429);
    assert_eq!(
        preview_error_of(&resp),
        "Preview lain sedang dibuat, coba lagi sebentar."
    );
    drop(held);

    post_preview(&app, &url, preview_form(tpl, &[])).await.assert_status(200);
    // The finished render gave the lock back.
    assert!(app::services::preview::try_hold_lock().is_some());
    Ok(())
}

#[laravel::test]
async fn preview_panel_lists_matching_templates(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let active = active_template_id(v1_id, "typst").await?;
    let (inactive, _) = bot_handler::save_new_template(
        v1_id,
        "lama.typ",
        "typst",
        "Lama",
        b"#lorem(3)".to_vec(),
    )
    .await?;
    db::table("doc_templates")
        .filter(col("id").eq(inactive))
        .update(values! { is_active: false })
        .await?;
    let docx = app::services::docx_gen::build_starter_docx().expect("starter docx");
    let (word, _) = bot_handler::save_new_template(v1_id, "w.docx", "docx", "Word", docx).await?;

    let html = app
        .get(&format!("/admin/doc-types/{v1_id}"))
        .with_session(admin_session())
        .await
        .text();
    let panel = element_text(&html, "id=\"preview-panel\"", "</section>");
    assert!(panel.contains(&format!("action=\"/admin/doc-types/{v1_id}/preview\"")), "{panel}");
    let select = element_text(panel, "id=\"pv_template\"", "</select>");
    assert!(select.contains(&format!("<option value=\"{active}\" selected")), "{select}");
    assert!(select.contains(&format!("<option value=\"{inactive}\">Lama · v")), "{select}");
    assert!(select.contains("(nonaktif)"), "{select}");
    // Word templates do not match a PDF version.
    assert!(!select.contains(&format!("<option value=\"{word}\"")), "{select}");
    assert!(panel.contains("name=\"photos\""), "{panel}");
    // The inline Typst editor has its own Preview button.
    let editor = element_text(&html, "id=\"editor\"", "</section>");
    assert!(editor.contains("data-preview-source"), "{editor}");
    Ok(())
}

#[laravel::test]
async fn preview_template_cannot_read_files_or_run_long(app: Application) -> laravel::Result<()> {
    let _serial = preview_serial().await;
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let tpl = active_template_id(v1_id, "typst").await?;
    let url = format!("/admin/doc-types/{v1_id}/preview");
    // A file next to the child process: a template still cannot read it.
    std::fs::write(preview_child_dir().join("rahasia.txt"), "ISI-RAHASIA-123").unwrap();
    preview::set_child_program(env!("CARGO_BIN_EXE_discord-doc-bot"), Some(preview_child_dir()));
    for source in ["#read(\".env\")", "#read(\"rahasia.txt\")", "#image(\"rahasia.txt\")"] {
        let resp = post_preview(&app, &url, preview_form(tpl, &[("template_source", source)])).await;
        resp.assert_status(422);
        let error = preview_error_of(&resp);
        assert!(error.contains("not found") || error.contains("tidak"), "{source}: {error}");
        assert!(!error.contains("ISI-RAHASIA"), "{error}");
    }

    // More than 60 pages.
    let pages = "#set page(width: 4cm, height: 3cm)\n#for i in range(121) [#if i > 0 { pagebreak() } Hal #i]";
    let resp = post_preview(&app, &url, preview_form(tpl, &[("template_source", pages)])).await;
    resp.assert_status(422);
    assert!(preview_error_of(&resp).contains("121 halaman"), "{}", preview_error_of(&resp));
    Ok(())
}

#[laravel::test]
async fn preview_child_is_killed_on_timeout(app: Application) -> laravel::Result<()> {
    let _serial = preview_serial().await;
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let tpl = active_template_id(v1_id, "typst").await?;
    let url = format!("/admin/doc-types/{v1_id}/preview");
    let timeout = std::time::Duration::from_secs(3);
    preview::set_timeout_for_tests(Some(timeout));
    // CPU-heavy, memory-light: 10^12 loop steps, so it never ends by itself on any machine.
    let heavy = "#let n = 0\n#for i in range(10000) { for j in range(10000) { for k in range(10000) { n += 1 } } }\n#n";
    let (resp, took) =
        post_preview_timed(&app, &url, preview_form(tpl, &[("template_source", heavy)])).await;
    preview::set_timeout_for_tests(None);
    resp.assert_status(504);
    assert_eq!(preview_error_of(&resp), preview::TIMEOUT_MESSAGE);
    // Stopped at the 3 s set here, not at the default 20 s; wide margin for slow CI runners.
    assert!(took >= timeout && took < timeout + std::time::Duration::from_secs(12), "{took:?}");
    // The child was killed and reaped before the 504: the preview gate is free right away.
    assert!(preview::try_hold_lock().is_some(), "preview gate still held after the kill");
    post_preview(&app, &url, preview_form(tpl, &[("template_source", "Halo")]))
        .await
        .assert_status(200);
    Ok(())
}

#[laravel::test]
async fn preview_child_without_result_is_too_heavy(app: Application) -> laravel::Result<()> {
    let _serial = preview_serial().await;
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let tpl = active_template_id(v1_id, "typst").await?;
    let url = format!("/admin/doc-types/{v1_id}/preview");
    // This test binary runs zero tests for `preview:render` and exits without an answer, as a
    // child killed by the memory or CPU limit does.
    preview::set_child_program(std::env::current_exe().unwrap(), None);
    let resp = post_preview(&app, &url, preview_form(tpl, &[])).await;
    preview::set_child_program(env!("CARGO_BIN_EXE_discord-doc-bot"), None);
    resp.assert_status(422);
    assert_eq!(preview_error_of(&resp), preview::HEAVY_MESSAGE);
    assert!(preview::try_hold_lock().is_some());
    Ok(())
}

#[laravel::test]
async fn preview_refuses_while_busy_draining_or_out_of_slots(app: Application) -> laravel::Result<()> {
    let _serial = preview_serial().await;
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let tpl = active_template_id(v1_id, "typst").await?;
    let url = format!("/admin/doc-types/{v1_id}/preview");
    let post = || app.post(&url).with_session(admin_session()).form(&preview_form(tpl, &[]));

    // A timed-out child that has not stopped yet.
    let held = preview::try_hold_lock().expect("lock free at start");
    preview::set_draining_for_tests(true);
    let resp = post().await;
    preview::set_draining_for_tests(false);
    resp.assert_status(429);
    assert_eq!(preview_error_of(&resp), preview::DRAINING_MESSAGE);
    drop(held);

    // Every shared render slot taken (bot generations).
    use app::services::render_limit;
    // A parallel test may hold one for a moment, and give it back before the request: wait for all.
    let mut slots = Vec::new();
    for _ in 0..render_limit::RENDER_SLOTS {
        slots.push(render_limit::acquire().await);
    }
    let resp = post().await;
    drop(slots);
    resp.assert_status(429);
    assert_eq!(preview_error_of(&resp), preview::RENDER_BUSY_MESSAGE);
    assert!(preview::try_hold_lock().is_some(), "preview gate kept after refusing");
    Ok(())
}

#[laravel::test]
async fn preview_requires_csrf_token(app: Application) -> laravel::Result<()> {
    let _serial = preview_serial().await;
    seeder::ensure_seeded().await?;
    let v1_id = doc_type_id_by_slug("d2p").await?;
    let tpl = active_template_id(v1_id, "typst").await?;
    let url = format!("/admin/doc-types/{v1_id}/preview");
    let session = json!({ "admin_authed": true, "_token": "token-preview-test" });

    // A cross-site POST without `_token` is refused before any render.
    let resp = app
        .post(&url)
        .header("sec-fetch-site", "cross-site")
        .with_session(session.clone())
        .form(&preview_form(tpl, &[]))
        .await;
    resp.assert_status(403);
    assert_eq!(resp.header("x-csrf-error"), Some("token-mismatch"));

    // With the session's token it goes through.
    let resp = app
        .post(&url)
        .header("sec-fetch-site", "cross-site")
        .with_session(session)
        .form(&preview_form(tpl, &[("_token", "token-preview-test")]))
        .await;
    let slots_busy = resp.status() == 429 && preview_error_of(&resp) == preview::RENDER_BUSY_MESSAGE;
    assert!(resp.status() == 200 || slots_busy, "{}", resp.status());
    Ok(())
}

/// The real binary as the admin server runs it: `preview:render` with a JSON request on stdin,
/// in an empty folder. It answers on stdout and creates nothing (no database, no logs there).
#[test]
fn preview_render_command_answers_on_stdout() {
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!("docbot-preview-cmd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let request = |source: &str| preview::ChildRequest {
        doc_slug: "d2p".into(),
        doc_name: "D2P".into(),
        doc_version: 2,
        schema: app::domain::schema::DocSchema::default(),
        template_label: "Standar".into(),
        template: preview::ChildTemplate::Typst { source: source.into() },
        photos: 3,
        generated_at: chrono::Utc::now(),
        lang: Default::default(),
    };
    let run = |request: &preview::ChildRequest| {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_discord-doc-bot"))
            .arg(preview::CHILD_COMMAND)
            .current_dir(&dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("app binary");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&serde_json::to_vec(request).unwrap())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        preview::parse_child_output(&out.stdout).expect("answer on stdout")
    };

    match run(&request("#sys.inputs.photos.len() foto")) {
        preview::ChildResponse::Ok { filename, .. } => {
            assert!(filename.starts_with("d2p-") && filename.ends_with(".pdf"), "{filename}")
        }
        other => panic!("{other:?}"),
    }
    match run(&request("#tidak_ada()")) {
        preview::ChildResponse::Error(error) => assert!(error.contains("tidak_ada"), "{error}"),
        other => panic!("{other:?}"),
    }
    let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    assert!(left.is_empty(), "the child wrote files: {left:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The preview child gets neither the server's secrets nor its `.env`. Runs itself again as "the
/// server", in a folder with a `.env` and with secrets in the environment.
#[tokio::test]
async fn preview_child_gets_no_secrets() {
    const SECRETS: [(&str, &str); 4] = [
        ("DATABASE_URL", "postgres://rahasia-db"),
        ("DISCORD_BOT_TOKEN", "rahasia-token"),
        ("ADMIN_PASSWORD", "rahasia-admin"),
        ("APP_KEY", "rahasia-kunci"),
    ];
    const SERVER_DIR: &str = "DOCBOT_TEST_SERVER_DIR";
    let Some(dir) = std::env::var_os(SERVER_DIR).map(std::path::PathBuf::from) else {
        let dir = std::env::temp_dir().join(format!("docbot-preview-env-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // An invalid line: the app refuses to start in a folder with this `.env`.
        std::fs::write(dir.join(".env"), "ADMIN_PASSWORD=rahasia-berkas\nbukan baris env\n").unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["preview_child_gets_no_secrets", "--exact", "--nocapture"])
            .current_dir(&dir)
            .env(SERVER_DIR, &dir)
            .envs(SECRETS)
            .output()
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        assert!(out.status.success(), "{}\n{}", text(&out.stdout), text(&out.stderr));
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };

    // A child that only records its environment and folder.
    let (name, script) = if cfg!(windows) {
        (
            "probe.bat",
            "@echo off\r\nset > \"%~dp0env.txt\"\r\ncd > \"%~dp0cwd.txt\"\r\ndir /a /b > \"%~dp0files.txt\"\r\n",
        )
    } else {
        (
            "probe.sh",
            "#!/bin/sh\nhere=$(dirname \"$0\")\nenv > \"$here/env.txt\"\npwd > \"$here/cwd.txt\"\nls -A > \"$here/files.txt\"\n",
        )
    };
    let probe = dir.join(name);
    std::fs::write(&probe, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    preview::set_child_program(&probe, None);
    let result = render_typst_preview("Halo", 1).await;
    assert_eq!(result.unwrap_err(), preview::PreviewError::Heavy, "the probe answers nothing");
    let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap();
    let env = read("env.txt");
    for (name, value) in SECRETS {
        assert!(std::env::var(name).is_ok_and(|v| v == value), "test setup: {name}");
        assert!(!env.contains(name) && !env.contains(value), "{name} reached the child:\n{env}");
    }
    assert!(!env.contains(SERVER_DIR), "only allowed variables are passed on:\n{env}");
    assert!(env.contains("RAYON_NUM_THREADS=1"), "{env}");
    let cwd = std::path::PathBuf::from(read("cwd.txt").trim());
    assert_ne!(cwd.file_name(), dir.file_name(), "the child ran in the server's folder");
    assert_eq!(read("files.txt").trim(), "", "the child's folder is not empty");
    assert!(!cwd.exists(), "the child's folder was left behind: {cwd:?}");

    // The real binary still renders: it needs none of those and never sees the broken `.env`.
    preview::set_child_program(env!("CARGO_BIN_EXE_discord-doc-bot"), None);
    let pdf = render_typst_preview("Halo", 1).await.expect("preview");
    assert!(pdf.starts_with(b"%PDF"));
}

/// Memory limits of the preview child, through the real binary. Linux only: production runs there.
#[cfg(target_os = "linux")]
mod preview_limits {
    use super::*;
    use app::services::seeder::{STARTER_D2P_TYPST, STARTER_D2P_V2_TYPST};
    use preview::PreviewError;

    #[tokio::test]
    async fn six_photos_fit_the_default_limit() {
        let _serial = preview_serial().await;
        for source in [STARTER_D2P_V2_TYPST, STARTER_D2P_TYPST] {
            let pdf = render_typst_preview(source, preview::MAX_PREVIEW_PHOTOS).await;
            assert!(pdf.expect("normal preview").starts_with(b"%PDF"));
        }
    }

    #[tokio::test]
    async fn tiny_limit_is_too_heavy() {
        let _serial = preview_serial().await;
        // Not even enough to start: a normal preview needs about 24 MB.
        preview::set_memory_limit_for_tests(Some(4));
        let result = render_typst_preview(STARTER_D2P_V2_TYPST, preview::MAX_PREVIEW_PHOTOS).await;
        preview::set_memory_limit_for_tests(None);
        assert_eq!(result.unwrap_err(), PreviewError::Heavy);
    }

    #[tokio::test]
    async fn memory_bombs_stop_in_the_child() {
        let _serial = preview_serial().await;
        for bomb in [
            // 200 million values: several GB as an array.
            "#let a = range(200000000)\n#a.len()",
            // Doubles a string 40 times: 1 TB.
            "#let s = \"x\"\n#for i in range(40) { s = s + s }\n#s.len()",
        ] {
            let started = std::time::Instant::now();
            let error = render_typst_preview(bomb, 1).await.unwrap_err();
            println!("{error:?} after {:?}: {bomb:?}", started.elapsed());
            assert!(matches!(error, PreviewError::Heavy | PreviewError::Template(_)), "{error:?}");
        }
        // This process, the server's part, is still fine.
        assert!(render_typst_preview("Halo", 1).await.expect("preview").starts_with(b"%PDF"));
    }

    /// Prints what a normal preview uses, to choose `PREVIEW_MEMORY_LIMIT_MB`:
    /// `cargo test --test e2e_bot_flow preview_limits::memory_usage -- --exact --nocapture`.
    #[tokio::test]
    async fn memory_usage() {
        use tokio::io::AsyncWriteExt;
        let _serial = preview_serial().await;
        for (name, source, photos) in [
            ("D2P v2, 6 photos", STARTER_D2P_V2_TYPST, 6),
            ("D2P v1, 6 photos", STARTER_D2P_TYPST, 6),
            ("one word, 1 photo", "Halo", 1),
        ] {
            let request = preview::ChildRequest {
                doc_slug: "d2p-v2".into(),
                doc_name: "D2P".into(),
                doc_version: 2,
                schema: app::domain::schema::DocSchema::default(),
                template_label: "Standar".into(),
                template: preview::ChildTemplate::Typst { source: source.into() },
                photos,
                generated_at: chrono::Utc::now(),
                lang: Default::default(),
            };
            let program = std::path::Path::new(env!("CARGO_BIN_EXE_discord-doc-bot"));
            let mut child = preview::child_command(program, &preview_child_dir())
                .env(preview::DEBUG_MEM_ENV, "1")
                .spawn()
                .expect("app binary");
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(&serde_json::to_vec(&request).unwrap()).await.unwrap();
            drop(stdin);
            let out = child.wait_with_output().await.unwrap();
            let usage = String::from_utf8_lossy(&out.stderr).into_owned();
            println!("{name} (limit {} MB):\n{}", preview::DEFAULT_CHILD_MEMORY_MB, usage.trim());
            let answer = preview::parse_child_output(&out.stdout);
            assert!(matches!(answer, Some(preview::ChildResponse::Ok { .. })), "{:?}: {usage}", out.status);
            for key in ["VmPeak:", "VmHWM:", "VmData:"] {
                assert!(usage.contains(key), "{key} missing: {usage}");
            }
        }
    }
}

// ==================== Create Doc against a fake Discord server ====================

const APP_ID: &str = "1583642823926882326";
/// `@original` of the interactions built by `admin_interaction`.
const ORIGINAL: &str = "/webhooks/1583642823926882326/tok_menu/messages/@original";
/// Followups of the same interactions.
const FOLLOWUP: &str = "/webhooks/1583642823926882326/tok_menu";
const CREATE_DOC_DONE: &str = "Dokumen selesai ✓ — file dikirim di bawah.";

fn fake_client(discord: &FakeDiscord) -> app::services::discord::DiscordClient {
    app::services::discord::DiscordClient::with_api_base(
        "test-bot-token".into(),
        APP_ID.into(),
        discord.base(),
    )
}

/// A D2P draft with one photo served by `discord`, ready for Create Doc.
async fn draft_with_photo(app: &Application, discord: &FakeDiscord) -> laravel::Result<i64> {
    post_signed_interaction(app, &click("start_doc:d2p"))
        .await
        .assert_ok();
    upload_photo(app, &discord.photo_url()).await;
    Ok(latest_session().await?.id)
}

/// Send one interaction and run its Create Doc job to the end.
async fn run_create_doc(discord: &FakeDiscord, payload: Value) -> laravel::Result<()> {
    let out = handle_direct(payload).await?;
    let job = out
        .deferred
        .unwrap_or_else(|| panic!("no job: {}", out.response));
    bot_handler::run_deferred_job(&fake_client(discord), job).await;
    Ok(())
}

fn methods_and_paths(requests: &[fake_discord::Recorded]) -> Vec<(&str, &str)> {
    requests
        .iter()
        .map(|r| (r.method.as_str(), r.path.as_str()))
        .collect()
}

/// The request posted the finished PDF publicly.
fn assert_public_pdf(request: &fake_discord::Recorded) {
    let payload = request.payload();
    assert_eq!(payload["flags"].as_u64().unwrap_or(0) & 64, 0, "{payload}");
    assert!(
        payload["content"].as_str().unwrap().contains("selesai!"),
        "{payload}"
    );
    let (filename, bytes) = request.file().expect("an uploaded file");
    assert!(filename.ends_with(".pdf"), "{filename}");
    assert!(bytes.starts_with(b"%PDF"));
}

/// The file columns of one `generation_logs` row.
#[derive(db::FromRow, Debug, PartialEq)]
struct FileColumns {
    filename: Option<String>,
    file_size: Option<i64>,
    file_platform: Option<String>,
    file_ref: Option<String>,
}

const NO_FILE: FileColumns = FileColumns {
    filename: None,
    file_size: None,
    file_platform: None,
    file_ref: None,
};

async fn latest_log_file() -> laravel::Result<FileColumns> {
    Ok(db::table("generation_logs")
        .select(["filename", "file_size", "file_platform", "file_ref"])
        .order_by(col("id").desc())
        .first()
        .await?
        .expect("a log row"))
}

/// The newest log points at the file `request` uploaded, as Discord's answer located it.
async fn assert_location_saved(request: &fake_discord::Recorded) -> laravel::Result<()> {
    let log = latest_log_file().await?;
    let (filename, bytes) = request.file().expect("an uploaded file");
    let message = request.answer();
    assert_eq!(log.filename, Some(filename));
    assert_eq!(log.file_size, Some(bytes.len() as i64));
    assert_eq!(log.file_platform.as_deref(), Some("discord"));
    let file_ref: Value = serde_json::from_str(log.file_ref.as_deref().unwrap()).unwrap();
    assert_eq!(
        file_ref,
        json!({
            "channel_id": message["channel_id"],
            "message_id": message["id"],
            "attachment_id": message["attachments"][0]["id"],
        })
    );
    Ok(())
}

#[laravel::test]
async fn create_doc_button_delivers_public_file_end_to_end(
    app: Application,
) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let discord = FakeDiscord::start();
    let draft = draft_with_photo(&app, &discord).await?;

    run_create_doc(&discord, click("create_doc")).await?;

    let requests = discord.api_requests();
    assert_eq!(
        methods_and_paths(&requests),
        [("POST", FOLLOWUP), ("PATCH", ORIGINAL)]
    );
    assert_public_pdf(&requests[0]);
    assert_eq!(requests[1].payload()["content"], CREATE_DOC_DONE);
    assert_eq!(requests[1].payload()["components"], json!([]));
    assert_eq!(session_status(draft).await?, "completed");
    assert_location_saved(&requests[0]).await?;
    Ok(())
}

#[laravel::test]
async fn create_doc_upload_failure_offers_retry_end_to_end(
    app: Application,
) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let discord = FakeDiscord::start();
    let draft = draft_with_photo(&app, &discord).await?;
    let before = session_status(draft).await?;

    discord.reply_next("POST", FOLLOWUP, 500, r#"{"message":"rusak"}"#);
    run_create_doc(&discord, click("create_doc")).await?;

    assert_eq!(session_status(draft).await?, before);
    assert_eq!(latest_log_file().await?, NO_FILE);
    // The user never got the file, so the admin log and success rate must not call it a success.
    let (status, error) = latest_log_status().await?;
    assert_eq!(status, "error");
    assert!(error.unwrap_or_default().contains("500"), "the reason is logged");
    let requests = discord.api_requests();
    assert_eq!(
        methods_and_paths(&requests),
        [("POST", FOLLOWUP), ("PATCH", ORIGINAL)]
    );
    let failed = requests[1].payload();
    assert!(
        failed["content"]
            .as_str()
            .unwrap()
            .contains("Gagal membuat dokumen"),
        "{failed}"
    );
    let retry = failed["components"][0]["components"][0]["custom_id"]
        .as_str()
        .expect("retry button");
    assert_eq!(retry, format!("create_doc:{draft}"));

    // Pressing that button delivers the same draft.
    discord.clear();
    run_create_doc(&discord, click(retry)).await?;
    let requests = discord.api_requests();
    assert_eq!(
        methods_and_paths(&requests),
        [("POST", FOLLOWUP), ("PATCH", ORIGINAL)]
    );
    assert_public_pdf(&requests[0]);
    assert_eq!(requests[1].payload()["content"], CREATE_DOC_DONE);
    assert_eq!(session_status(draft).await?, "completed");
    assert_location_saved(&requests[0]).await?;
    assert_eq!(latest_log_status().await?, ("success".to_string(), None));
    Ok(())
}

#[laravel::test]
async fn a_document_too_large_for_discord_says_what_to_do(
    app: Application,
) -> laravel::Result<()> {
    const TOO_LARGE: &str = r#"{"message":"Request entity too large","code":40005}"#;
    seeder::ensure_seeded().await?;
    let discord = FakeDiscord::start();
    let draft = draft_with_photo(&app, &discord).await?;
    let before = session_status(draft).await?;

    discord.reply_next("POST", FOLLOWUP, 413, TOO_LARGE);
    run_create_doc(&discord, click("create_doc")).await?;
    let failed = discord.api_requests().last().unwrap().payload();
    let text = content_text(&failed);
    assert!(text.contains("terlalu besar untuk Discord"), "{failed}");
    assert!(text.contains("lewat Telegram") && text.contains("tetap tersimpan"), "{failed}");
    // Trying again would fail again.
    assert_eq!(failed["components"], json!([]));
    assert_eq!(session_status(draft).await?, before);
    let (status, error) = latest_log_status().await?;
    assert_eq!(status, "error");
    assert!(error.unwrap_or_default().contains("terlalu besar"));

    // The same for `!create_doc`, which sends a channel message.
    discord.clear();
    discord.reply_next("POST", CHANNEL_MESSAGES, 200, r#"{"id":"1"}"#);
    discord.reply_next("POST", CHANNEL_MESSAGES, 413, TOO_LARGE);
    gateway_create_doc(&discord).await?;
    let failed = discord.api_requests().last().unwrap().payload();
    let text = content_text(&failed);
    assert!(text.contains("terlalu besar untuk Discord"), "{failed}");
    assert_eq!(text.matches("tetap tersimpan").count(), 1, "{failed}");
    assert_eq!(session_status(draft).await?, before);
    Ok(())
}

/// Status and error message of the newest `generation_logs` row.
async fn latest_log_status() -> laravel::Result<(String, Option<String>)> {
    #[derive(db::FromRow)]
    struct Row {
        status: String,
        error_message: Option<String>,
    }
    let row: Option<Row> = db::table("generation_logs")
        .select(["status", "error_message"])
        .order_by(col("id").desc())
        .first()
        .await?;
    let row = row.expect("a log row");
    Ok((row.status, row.error_message))
}

/// `!create_doc` typed by the admin in channel 555666777.
async fn gateway_create_doc(discord: &FakeDiscord) -> laravel::Result<()> {
    let settings = laravel::config()
        .section::<app::config::services::BotSettings>()
        .clone();
    let message = serde_json::from_value(json!({
        "id": "31",
        "channel_id": "555666777",
        "author": { "id": ADMIN_KEY, "username": "ardnoan" },
        "content": "!create_doc"
    }))
    .unwrap();
    bot_handler::handle_gateway_message(&fake_client(discord), &settings, message).await
}

#[laravel::test]
async fn slash_and_gateway_create_doc_deliver_end_to_end(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let discord = FakeDiscord::start();

    // `/create_doc`: the public deferred reply itself gets the file.
    let draft = draft_with_photo(&app, &discord).await?;
    run_create_doc(
        &discord,
        admin_interaction(2, json!({ "name": "create_doc" })),
    )
    .await?;
    let requests = discord.api_requests();
    assert_eq!(methods_and_paths(&requests), [("PATCH", ORIGINAL)]);
    assert_public_pdf(&requests[0]);
    assert_eq!(session_status(draft).await?, "completed");
    assert_location_saved(&requests[0]).await?;

    // `!create_doc`: a notice, then the file, both as channel messages from the bot.
    const CHANNEL: &str = "/channels/555666777/messages";
    discord.clear();
    let draft = draft_with_photo(&app, &discord).await?;
    gateway_create_doc(&discord).await?;
    let requests = discord.api_requests();
    assert_eq!(
        methods_and_paths(&requests),
        [("POST", CHANNEL), ("POST", CHANNEL)]
    );
    for request in &requests {
        assert_eq!(request.authorization.as_deref(), Some("Bot test-bot-token"));
    }
    assert!(requests[0].file().is_none());
    assert_public_pdf(&requests[1]);
    assert_eq!(session_status(draft).await?, "completed");
    assert_location_saved(&requests[1]).await?;
    Ok(())
}

/// Discord accepted the file, but its answer doesn't say where: the document is still done.
/// Discord has the file once it answers 200. A body that never arrives must not keep the user
/// waiting on "Sedang menyusun dokumen" until the 60-second client timeout.
#[laravel::test]
async fn stalled_upload_answer_does_not_hold_up_create_doc(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let discord = FakeDiscord::start();
    let draft = draft_with_photo(&app, &discord).await?;
    discord.clear();
    discord.stall_body_next("POST", FOLLOWUP);

    let started = std::time::Instant::now();
    run_create_doc(&discord, click("create_doc")).await?;
    let took = started.elapsed();

    assert!(took < std::time::Duration::from_secs(20), "{took:?}");
    assert_eq!(session_status(draft).await?, "completed");
    assert_eq!(latest_log_file().await?, NO_FILE);
    assert_eq!(latest_log_status().await?, ("success".to_string(), None));
    let requests = discord.api_requests();
    assert_eq!(requests[1].payload()["content"], CREATE_DOC_DONE);
    Ok(())
}

#[laravel::test]
async fn unreadable_upload_answer_still_completes_create_doc(
    app: Application,
) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let discord = FakeDiscord::start();
    for answer in [
        r#"{"id":"1","channel_id":"2"}"#,
        r#"{"id":"1","channel_id":"2","attachments":[]}"#,
        r#"{"id":"1","channel_id":"2","attachments":[{"filename":"a.pdf"}]}"#,
        r#"{"channel_id":"2","attachments":[{"id":"3"}]}"#,
        r#"{"id":"../1","channel_id":"2","attachments":[{"id":"3"}]}"#,
        "bukan json",
        "",
    ] {
        let draft = draft_with_photo(&app, &discord).await?;
        discord.clear();
        discord.reply_next("POST", FOLLOWUP, 200, answer);
        run_create_doc(&discord, click("create_doc")).await?;

        assert_eq!(session_status(draft).await?, "completed", "{answer}");
        assert_eq!(latest_log_file().await?, NO_FILE, "{answer}");
        let requests = discord.api_requests();
        assert_eq!(requests.len(), 2, "{answer}");
        assert_eq!(
            requests[1].payload()["content"],
            CREATE_DOC_DONE,
            "{answer}"
        );
    }
    Ok(())
}

// ==================== Downloading a sent document from the admin ====================

const MESSAGE: &str = "/channels/999888777/messages/1500000000000000000";
const FILE_REF: &str = r#"{"channel_id":"999888777","message_id":"1500000000000000000","attachment_id":"1500000000000000001"}"#;
const CDN_URL: &str =
    "https://cdn.discordapp.com/attachments/999888777/1500000000000000001/d2p.pdf?ex=1&is=2&hm=3";
const FILE_DELETED: &str = "Pesan dokumen ini sudah dihapus di Discord.";
const FILE_NO_ACCESS: &str = "Bot tidak bisa membaca channel tempat dokumen ini dikirim.";
const DISCORD_UNREACHABLE: &str = "Discord tidak bisa dihubungi. Coba lagi sebentar.";
const FILE_NOT_RECORDED: &str = "Lokasi dokumen ini tidak tercatat.";

async fn insert_log(
    status: &str,
    platform: Option<&str>,
    file_ref: Option<&str>,
) -> laravel::Result<i64> {
    let now = laravel::now();
    db::table("generation_logs")
        .insert_get_id(
            values! {
                session_id: 1i64,
                discord_user_id: ADMIN_KEY,
                doc_type_slug: "d2p",
                output_format: "pdf",
                photo_count: 1i32,
                duration_ms: 10i64,
                status: status,
                file_platform: platform,
                file_ref: file_ref,
                created_at: now.clone(),
                updated_at: now,
            },
            "id",
        )
        .await
}

/// Discord's message object holding one attachment with this id and URL.
fn message_with_attachment(id: &str, url: &str) -> Value {
    json!({
        "id": "1500000000000000000",
        "channel_id": "999888777",
        "author": { "id": APP_ID, "username": "docbot", "bot": true },
        "attachments": [{ "id": id, "filename": "d2p.pdf", "size": 9, "url": url }],
    })
}

async fn download(app: &Application, log_id: i64) -> TestResponse {
    app.get(&format!("/admin/logs/{log_id}/download"))
        .with_session(admin_session())
        .await
}

fn assert_download_refused(step: &str, resp: &TestResponse, message: &str) {
    assert_eq!(resp.status(), 302, "{step}");
    resp.assert_redirect_to("/admin/logs");
    assert_eq!(flash_error_of(resp), message, "{step}");
}

#[laravel::test]
async fn sent_document_downloads_from_a_fresh_discord_link(
    app: Application,
) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let discord = FakeDiscord::start();
    app.swap(fake_client(&discord));

    // The log Create Doc itself wrote is enough to find the file again.
    draft_with_photo(&app, &discord).await?;
    run_create_doc(&discord, click("create_doc")).await?;
    let message = discord.api_requests()[0].answer();
    let path = format!(
        "/channels/{}/messages/{}",
        message["channel_id"].as_str().unwrap(),
        message["id"].as_str().unwrap()
    );
    let log_id: Option<i64> = db::table("generation_logs")
        .order_by(col("id").desc())
        .value("id")
        .await?;

    discord.clear();
    discord.reply_next("GET", &path, 200, &message);
    let resp = download(&app, log_id.unwrap()).await;
    assert_eq!(resp.status(), 302);
    resp.assert_redirect_to(message["attachments"][0]["url"].as_str().unwrap());
    resp.assert_header("cache-control", "no-store");
    resp.assert_header("referrer-policy", "no-referrer");

    // Only the message was asked for, as the bot; the file itself is left to the browser.
    let requests = discord.api_requests();
    assert_eq!(methods_and_paths(&requests), [("GET", path.as_str())]);
    assert_eq!(
        requests[0].authorization.as_deref(),
        Some("Bot test-bot-token")
    );
    Ok(())
}

#[laravel::test]
async fn failed_downloads_explain_why_on_the_log_page(app: Application) -> laravel::Result<()> {
    let discord = FakeDiscord::start();
    app.swap(fake_client(&discord));
    let log_id = insert_log("success", Some("discord"), Some(FILE_REF)).await?;

    let same_id = |url: &str| message_with_attachment("1500000000000000001", url).to_string();
    let no_files = json!({
        "id": "1500000000000000000",
        "channel_id": "999888777",
        "author": { "id": APP_ID, "username": "docbot" },
        "attachments": [],
    });
    let cases = [
        (
            "message deleted",
            404,
            r#"{"code":10008}"#.to_string(),
            FILE_DELETED,
        ),
        (
            "attachment deleted",
            200,
            no_files.to_string(),
            FILE_DELETED,
        ),
        (
            "another attachment only",
            200,
            message_with_attachment("77", CDN_URL).to_string(),
            FILE_DELETED,
        ),
        (
            "no access",
            403,
            r#"{"code":50001}"#.to_string(),
            FILE_NO_ACCESS,
        ),
        ("bad token", 401, "{}".to_string(), DISCORD_UNREACHABLE),
        ("rate limited", 429, "{}".to_string(), DISCORD_UNREACHABLE),
        ("Discord down", 500, "{}".to_string(), DISCORD_UNREACHABLE),
        ("not JSON", 200, "<html>".to_string(), DISCORD_UNREACHABLE),
        (
            "lookalike host",
            200,
            same_id("https://cdn.discordapp.com.evil.test/d2p.pdf"),
            DISCORD_UNREACHABLE,
        ),
        (
            "plain http",
            200,
            same_id("http://cdn.discordapp.com/d2p.pdf"),
            DISCORD_UNREACHABLE,
        ),
    ];
    for (step, status, body, message) in cases {
        discord.reply_next("GET", MESSAGE, status, body);
        assert_download_refused(step, &download(&app, log_id).await, message);
    }
    discord.hang_up_next("GET", MESSAGE);
    assert_download_refused(
        "network",
        &download(&app, log_id).await,
        DISCORD_UNREACHABLE,
    );

    // The message really shows up on the page, not only in the session.
    app.get("/admin/logs")
        .with_session(json!({ "admin_authed": true, "flash_error": FILE_DELETED }))
        .await
        .assert_ok()
        .assert_see(FILE_DELETED);

    // The other CDN host works, and nothing above broke the log itself.
    let media = CDN_URL.replace("cdn.discordapp.com", "media.discordapp.net");
    discord.reply_next("GET", MESSAGE, 200, same_id(&media));
    download(&app, log_id).await.assert_redirect_to(&media);
    Ok(())
}

#[laravel::test]
async fn logs_without_a_usable_location_are_not_asked_from_discord(
    app: Application,
) -> laravel::Result<()> {
    let discord = FakeDiscord::start();
    app.swap(fake_client(&discord));
    assert_download_refused("unknown id", &download(&app, 999).await, FILE_NOT_RECORDED);

    for (platform, file_ref) in [
        (None, None),
        (Some("discord"), None),
        (Some("telegram"), Some(FILE_REF)),
        (Some("discord"), Some("bukan json")),
        (Some("discord"), Some(r#"{"channel_id":"1"}"#)),
        (
            Some("discord"),
            Some(r#"{"channel_id":"../users","message_id":"@me","attachment_id":"1"}"#),
        ),
    ] {
        let log_id = insert_log("success", platform, file_ref).await?;
        let step = format!("{platform:?} {file_ref:?}");
        assert_download_refused(&step, &download(&app, log_id).await, FILE_NOT_RECORDED);
    }
    assert_eq!(discord.api_requests().len(), 0);
    Ok(())
}

#[laravel::test]
async fn download_needs_an_admin_login(app: Application) -> laravel::Result<()> {
    let discord = FakeDiscord::start();
    app.swap(fake_client(&discord));
    let log_id = insert_log("success", Some("discord"), Some(FILE_REF)).await?;
    app.get(&format!("/admin/logs/{log_id}/download"))
        .await
        .assert_redirect_to("/admin/login");
    assert_eq!(discord.api_requests().len(), 0);
    Ok(())
}

/// The table row of log `id`, up to the end of its last cell.
fn log_row(html: &str, id: i64) -> &str {
    element_text(html, &format!("<td class=\"mono\">#{id}</td>"), "</tr>")
}

#[laravel::test]
async fn log_tables_offer_download_only_with_a_location(app: Application) -> laravel::Result<()> {
    let sent = insert_log("success", Some("discord"), Some(FILE_REF)).await?;
    // Logs from before this feature have NULL in every file column.
    let old = insert_log("success", None, None).await?;
    let failed = insert_log("error", None, None).await?;

    for page in ["/admin", "/admin/logs"] {
        let html = app
            .get(page)
            .with_session(admin_session())
            .await
            .assert_ok()
            .text();
        let link = |id: i64| format!("href=\"/admin/logs/{id}/download\"");

        let row = log_row(&html, sent);
        assert!(row.contains(&link(sent)), "{page}: {row}");
        assert!(!row.contains("Tidak tercatat"), "{page}: {row}");
        let row = log_row(&html, old);
        assert!(row.contains("Tidak tercatat"), "{page}: {row}");
        assert!(!row.contains("/download"), "{page}: {row}");
        let row = log_row(&html, failed);
        assert!(!row.contains("Tidak tercatat"), "{page}: {row}");
        assert!(!row.contains("/download"), "{page}: {row}");
    }
    Ok(())
}

const CHANNEL_MESSAGES: &str = "/channels/555666777/messages";

/// A click on the bot's message in channel 555666777.
fn click_in_channel(custom_id: &str) -> Value {
    let mut payload = public_click(custom_id);
    payload["channel_id"] = json!("555666777");
    payload
}

#[laravel::test]
async fn create_doc_waits_out_a_short_rate_limit(app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let discord = FakeDiscord::start();
    let draft = draft_with_photo(&app, &discord).await?;

    discord.reply_next("POST", FOLLOWUP, 429, r#"{"retry_after":0.02}"#);
    discord.reply_next("PATCH", ORIGINAL, 429, "error code: 1015\n");
    run_create_doc(&discord, click_in_channel("create_doc")).await?;

    let requests = discord.api_requests();
    assert_eq!(
        methods_and_paths(&requests),
        [("POST", FOLLOWUP), ("POST", FOLLOWUP), ("PATCH", ORIGINAL), ("PATCH", ORIGINAL)]
    );
    // The repeated upload is complete.
    assert_public_pdf(&requests[1]);
    assert_eq!(requests[3].payload()["content"], CREATE_DOC_DONE);
    assert_eq!(session_status(draft).await?, "completed");
    let agent = requests[0].user_agent.as_deref().unwrap_or_default();
    assert!(agent.starts_with("DiscordBot (http"), "{agent}");
    Ok(())
}

#[laravel::test]
async fn create_doc_goes_to_the_channel_when_interactions_are_blocked(
    app: Application,
) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let discord = FakeDiscord::start();
    let blocked = r#"{"retry_after":3600}"#;

    let draft = draft_with_photo(&app, &discord).await?;
    discord.reply_next("POST", FOLLOWUP, 429, blocked);
    run_create_doc(&discord, click_in_channel("create_doc")).await?;
    let requests = discord.api_requests();
    assert_eq!(
        methods_and_paths(&requests),
        [("POST", FOLLOWUP), ("POST", CHANNEL_MESSAGES), ("PATCH", ORIGINAL)]
    );
    assert_public_pdf(&requests[1]);
    assert_eq!(requests[1].authorization.as_deref(), Some("Bot test-bot-token"));
    assert_location_saved(&requests[1]).await?;
    assert_eq!(session_status(draft).await?, "completed");

    // Nothing gets the file through: the user is told, and can try again.
    let draft = draft_with_photo(&app, &discord).await?;
    discord.clear();
    discord.reply_next("POST", FOLLOWUP, 429, blocked);
    discord.reply_next("POST", CHANNEL_MESSAGES, 429, blocked);
    discord.reply_next("PATCH", ORIGINAL, 429, blocked);
    run_create_doc(&discord, click_in_channel("create_doc")).await?;
    let requests = discord.api_requests();
    assert_eq!(requests.len(), 4, "{:?}", methods_and_paths(&requests));
    assert_eq!(requests[3].path, CHANNEL_MESSAGES);
    let told = requests[3].payload();
    assert!(told["content"].as_str().unwrap().contains("membatasi"), "{told}");
    let retry = told["components"][0]["components"][0]["custom_id"].as_str().unwrap();
    assert_eq!(retry, format!("create_doc:{draft}"));

    // The retry button in the channel disappears when it is used.
    let out = handle_direct(click_in_channel(retry)).await?;
    assert_eq!(out.response["type"], 7, "{}", out.response);
    assert_eq!(out.response["data"]["components"], json!([]));
    Ok(())
}

/// A message by `user` with one photo, handled as the Gateway would.
async fn drop_photo(
    client: &app::services::discord::DiscordClient,
    discord: &FakeDiscord,
    user: &str,
) -> laravel::Result<()> {
    let settings = laravel::config()
        .section::<app::config::services::BotSettings>()
        .clone();
    let message = serde_json::from_value(json!({
        "id": "31",
        "channel_id": "555666777",
        "author": { "id": user, "username": "orang" },
        "content": "",
        "attachments": [{
            "id": "1", "filename": "a.jpg", "content_type": "image/jpeg", "size": 9,
            "url": discord.photo_url(),
        }]
    }))
    .unwrap();
    bot_handler::handle_gateway_message(client, &settings, message).await
}

fn button_ids(payload: &Value) -> Vec<String> {
    payload["components"][0]["components"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|button| button["custom_id"].as_str().unwrap().to_string())
        .collect()
}

#[laravel::test]
async fn channel_buttons_disappear_once_used(_app: Application) -> laravel::Result<()> {
    const OTHER: &str = "700700700700";
    seeder::ensure_seeded().await?;
    let now = laravel::now();
    db::table("discord_users")
        .insert(values! {
            discord_user_id: OTHER,
            role: "user",
            is_allowed: true,
            created_at: now.clone(),
            updated_at: now,
        })
        .await?;
    let discord = FakeDiscord::start();
    let client = fake_client(&discord);
    let by_other = |custom_id: &str| {
        let mut payload = click_in_channel(custom_id);
        payload["user"]["id"] = json!(OTHER);
        payload
    };
    handle_direct(click("start_doc:d2p")).await?;
    handle_direct(by_other("start_doc:d2p")).await?;
    let draft: Option<i64> = db::table("doc_sessions")
        .filter(col("discord_user_id").eq(ADMIN_KEY))
        .value("id")
        .await?;
    let draft = draft.unwrap();

    drop_photo(&client, &discord, ADMIN_KEY).await?;
    drop_photo(&client, &discord, OTHER).await?;
    drop_photo(&client, &discord, ADMIN_KEY).await?;
    // Only the newest message of each user keeps its buttons.
    let requests = discord.api_requests();
    let first = requests[0].answer()["id"].as_str().unwrap().to_string();
    let first = format!("{CHANNEL_MESSAGES}/{first}");
    assert_eq!(
        methods_and_paths(&requests),
        [
            ("POST", CHANNEL_MESSAGES),
            ("POST", CHANNEL_MESSAGES),
            ("POST", CHANNEL_MESSAGES),
            ("PATCH", first.as_str()),
        ]
    );
    assert_eq!(requests[3].payload(), json!({ "components": [] }));
    let ids = button_ids(&requests[2].payload());
    assert_eq!(ids, [format!("create_doc#{draft}"), format!("cancel_doc#{draft}")]);

    // Someone else's click changes neither the message nor any draft.
    for id in &ids {
        let out = handle_direct(by_other(id)).await?;
        assert_ephemeral_notice(id, &out.response);
        assert!(out.deferred.is_none(), "{id}");
    }

    let out = handle_direct(click_in_channel(&ids[0])).await?;
    assert_eq!(out.response["type"], 7, "{}", out.response);
    assert_eq!(out.response["data"]["components"], json!([]));
    assert!(content_of_body(&out.response).contains("Sedang menyusun"));
    bot_handler::run_deferred_job(&client, out.deferred.unwrap()).await;
    assert_eq!(session_status(draft).await?, "completed");
    Ok(())
}

#[laravel::test]
async fn a_public_guided_draft_stays_in_one_message(_app: Application) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let choice = guided_uat_choice("uat-satu").await?;
    let pick = |menu: String| {
        let mut payload = select_choice(&choice);
        payload["data"]["custom_id"] = json!(menu);
        payload["message"] = json!({ "id": "800", "flags": 0 });
        payload
    };
    let menu = select_choice(&choice)["data"]["custom_id"].as_str().unwrap().to_string();
    // Picking from someone else's menu leaves it there.
    let out = handle_direct(pick(format!("{menu}#123"))).await?;
    assert_ephemeral_notice("menu of another user", &out.response);

    let out = handle_direct(pick(format!("{menu}#{ADMIN_KEY}"))).await?;
    assert_eq!(out.response["type"], 7, "{}", out.response);
    let open = button_ids(&out.response["data"])[0].clone();
    assert!(open.starts_with("open_field:project_name#"), "{open}");

    let modal = handle_direct(click_in_channel(&open)).await?;
    let modal_id = modal.response["data"]["custom_id"].as_str().unwrap().to_string();
    let mut submit = modal_submit("project_name", "IBSS", true);
    submit["data"]["custom_id"] = json!(modal_id);
    submit["message"] = json!({ "id": "800", "flags": 0 });
    let out = handle_direct(submit.clone()).await?;
    assert_eq!(out.response["type"], 7, "{}", out.response);
    assert!(content_of_body(&out.response).contains("Catatan"), "{}", out.response);
    let ids = button_ids(&out.response["data"]);
    assert!(ids.iter().any(|id| id.starts_with("skip_field:notes#")), "{ids:?}");

    // A form left open from before a new draft must not fill the new one.
    handle_direct(pick(format!("{menu}#{ADMIN_KEY}"))).await?;
    let out = handle_direct(submit).await?;
    assert_ephemeral_notice("old form", &out.response);
    Ok(())
}

#[laravel::test]
async fn every_page_links_icons_that_load_without_login(app: Application) {
    let login = app.get("/admin/login").await;
    let dashboard = app.get("/admin").with_session(admin_session()).await;
    for page in [login, dashboard] {
        page.assert_ok();
        let html = page.text();
        let links: Vec<&str> = html
            .split("href=\"/icons/")
            .skip(1)
            .map(|rest| rest.split('"').next().unwrap())
            .collect();
        assert_eq!(links.len(), 4, "{links:?}");
        for link in links {
            let icon = app.get(&format!("/icons/{link}")).await;
            icon.assert_ok();
            let kind = if link.ends_with("svg") { "image/svg+xml" } else { "image/png" };
            icon.assert_header("content-type", kind);
        }
    }
    let icon = app.get("/favicon.ico").await;
    icon.assert_ok();
    icon.assert_header("content-type", "image/png");
}

#[laravel::test]
async fn capture_d2p_takes_ten_discord_photos_and_a_typed_name(
    _app: Application,
) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    db::table("doc_types")
        .filter(col("slug").ne("d2p-v3"))
        .update(values! { is_active: false })
        .await?;
    let discord = FakeDiscord::start();
    let client = fake_client(&discord);
    let settings = laravel::config()
        .section::<app::config::services::BotSettings>()
        .clone();
    let say = async |content: &str, photos: usize| {
        let attachments: Vec<Value> = (1..=photos)
            .map(|i| json!({
                "id": i.to_string(), "filename": format!("capture-{i}.jpg"),
                "content_type": "image/jpeg", "size": 9, "url": discord.photo_url(),
            }))
            .collect();
        let message = serde_json::from_value(json!({
            "id": "31",
            "channel_id": "555666777",
            "author": { "id": ADMIN_KEY, "username": "ardnoan" },
            "content": content,
            "attachments": attachments,
        }))
        .unwrap();
        bot_handler::handle_gateway_message(&client, &settings, message).await
    };

    // One active document: no menu, straight to the first step with its buttons.
    say("!start", 0).await?;
    let first = discord.api_requests()[0].payload();
    assert!(content_text(&first).contains("Capture D2P v3"), "{first}");
    assert!(!button_ids(&first).is_empty(), "{first}");
    say("", 10).await?;
    say("Billing Payment src/payment", 0).await?;
    let draft = latest_session().await?.id;
    discord.clear();
    run_create_doc(&discord, click_in_channel("create_doc")).await?;
    let requests = discord.api_requests();
    let (name, bytes) = requests.iter().find_map(|r| r.file()).expect("the document");
    assert!(name.starts_with("Capture D2P ") && name.ends_with(" Billing Payment src-payment.pdf"), "{name}");
    assert!(bytes.starts_with(b"%PDF"));
    assert_eq!(session_status(draft).await?, "completed");
    let photos = db::table("session_photos").filter(col("session_id").eq(draft)).count().await?;
    assert_eq!(photos, 10);
    Ok(())
}

fn content_text(payload: &Value) -> &str {
    payload["content"].as_str().unwrap_or_default()
}

#[laravel::test]
async fn discord_files_that_are_no_photos_are_named_not_saved(
    _app: Application,
) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    let discord = FakeDiscord::start();
    let client = fake_client(&discord);
    let settings = laravel::config()
        .section::<app::config::services::BotSettings>()
        .clone();
    let photo = discord.photo_url();
    let fake = photo.replace("1.jpg", "palsu.jpg");
    let file = |name: &str, kind: &str, url: &str, width: Option<u64>| {
        json!({
            "id": name, "filename": name, "content_type": kind, "size": 9, "url": url,
            "width": width,
        })
    };
    // Sends the files in one message and returns the bot's answer.
    let drop_files = async |files: Vec<Value>| -> laravel::Result<Value> {
        discord.clear();
        let message = serde_json::from_value(json!({
            "id": "31",
            "channel_id": "555666777",
            "author": { "id": ADMIN_KEY, "username": "ardnoan" },
            "content": "",
            "attachments": files,
        }))
        .unwrap();
        bot_handler::handle_gateway_message(&client, &settings, message).await?;
        Ok(discord.api_requests()[0].payload())
    };
    let saved = async || db::table("session_photos").count().await;
    let txt = || file("catatan.txt", "text/plain; charset=utf-8", &photo, None);

    let told = drop_files(vec![txt()]).await?;
    assert!(content_text(&told).contains("Belum ada draft"), "{told}");

    handle_direct(click("start_doc:d2p")).await?;
    let told = drop_files(vec![txt()]).await?;
    assert!(content_text(&told).contains("1 file dilewati (`catatan.txt`)"), "{told}");
    assert!(button_ids(&told).is_empty(), "{told}");
    assert_eq!(saved().await?, 0);

    let told = drop_files(vec![
        file("a.jpg", "image/jpeg", &photo, None),
        txt(),
        file("IMG_1.HEIC", "image/heic", &photo, Some(3024)),
        file("palsu.jpg", "image/jpeg", &fake, None),
        // Measured by Discord, so its content is not asked for.
        file("b.png", "image/png", &fake, Some(1080)),
    ])
    .await?;
    let text = content_text(&told);
    assert!(text.contains("2 foto tersimpan"), "{told}");
    assert!(
        text.contains("3 file dilewati (`catatan.txt`, `IMG_1.HEIC`, `palsu.jpg`)"),
        "{told}"
    );
    assert!(!button_ids(&told).is_empty(), "{told}");
    assert_eq!(saved().await?, 2);
    Ok(())
}

#[laravel::test]
async fn migration_widens_photos_only_in_an_untouched_capture_d2p(
    _app: Application,
) -> laravel::Result<()> {
    let run = || db::transaction(async |tx| seeder::widen_capture_d2p_photos(tx).await);
    clear_doc_types().await?;
    assert_eq!(run().await?, 0);
    seeder::ensure_seeded().await?;
    assert_eq!(run().await?, 0, "a fresh install already has the new template");

    let old = include_str!("../resources/templates/d2p_v3.typ").replace("\r\n", "\n");
    let new = include_bytes!("../resources/templates/d2p_v3_full.typ").to_vec();
    let store = async |source: String| {
        db::table("doc_templates")
            .filter(col("filename").eq("d2p_v3.typ"))
            .update(values! { content_bytes: source.into_bytes() })
            .await
    };
    let stored = async || -> laravel::Result<Vec<u8>> {
        let bytes: Option<Vec<u8>> = db::table("doc_templates")
            .filter(col("filename").eq("d2p_v3.typ"))
            .value("content_bytes")
            .await?;
        Ok(bytes.unwrap())
    };
    let changed = old.replace("82mm", "90mm");
    store(changed.clone()).await?;
    assert_eq!(run().await?, 0, "an admin's own template stays");
    assert_eq!(stored().await?, changed.into_bytes());

    for source in [old.clone(), old.replace('\n', "\r\n")] {
        store(source).await?;
        assert_eq!(run().await?, 1);
        assert_eq!(stored().await?, new);
    }
    Ok(())
}
