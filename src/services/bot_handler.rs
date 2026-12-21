use std::collections::BTreeMap;

use laravel::Result;
use laravel::db::{self, col, values};
use serde_json::{Value, json};

use crate::config::services::BotSettings;
use crate::domain::schema::{DocSchema, InputMode, OutputFormat, PortableDocConfig};
use crate::domain::session_machine::{
    self, STATUS_CANCELLED, STATUS_COLLECTING_FIELDS, STATUS_COLLECTING_PHOTOS, STATUS_COMPLETED,
    STATUS_GENERATING,
};
use crate::services::catalog::{self, StartOutcome};
use crate::services::discord::{
    self, ButtonDef, CALLBACK_PONG, DiscordAttachment, DiscordClient, DiscordInteraction,
    DiscordMessage, DiscordUser, INTERACTION_APP_COMMAND, INTERACTION_MESSAGE_COMPONENT,
    INTERACTION_MODAL_SUBMIT, INTERACTION_PING, SelectDef,
};
use crate::services::doc_service::{
    DocSessionRow, DocTypeRow, SessionPhotoRow, generate_document_for_session,
    log_generation_error, record_upload_timing,
};

/// `custom_id` of the `/start` select menu of document choices.
const START_SELECT_ID: &str = "pilih_dokumen";
const CHOICE_UNAVAILABLE: &str = "Pilihan ini sudah tidak aktif. Jalankan /start lagi.";
/// Shown in place of the Create Doc message while the document is generated.
const CREATE_DOC_PENDING: &str = "Sedang menyusun dokumen…";

type ButtonRows = Vec<Vec<ButtonDef>>;

/// Outcome of a step: `Ok` is the next prompt, which replaces the message the button sat on;
/// `Err` is a notice sent on its own, leaving that message and its buttons in place so the user
/// can fix things and try again.
type StepReply = std::result::Result<(String, ButtonRows), String>;

/// The reply as plain text plus buttons, for paths that always send a new message.
fn reply_parts(reply: StepReply) -> (String, ButtonRows) {
    reply.unwrap_or_else(|notice| (notice, Vec::new()))
}

/// Reply to a button: the next step replaces the message (type 7), a notice is ephemeral.
fn component_reply(reply: StepReply) -> InteractionOutcome {
    let response = match reply {
        Ok((content, rows)) => discord::update_message_response(&content, &rows),
        Err(notice) => discord::msg_response(&notice, &[], true),
    };
    InteractionOutcome {
        response,
        deferred: None,
    }
}

/// What replaces the Create Doc message when generation fails. From a button the message has
/// lost its buttons, so it gets a "Coba lagi" button.
fn create_doc_failure_reply(err: &str, from_button: bool) -> (String, ButtonRows) {
    if !from_button {
        return (format!("Gagal membuat dokumen: {err}"), Vec::new());
    }
    (
        format!("Gagal membuat dokumen: {err}\n\nDraft Anda tetap tersimpan. Tekan **Coba lagi**."),
        vec![vec![ButtonDef::success("Coba lagi", "create_doc")]],
    )
}

fn lerr(e: impl std::fmt::Display) -> laravel::Error {
    laravel::Error::msg(e.to_string())
}

#[derive(Debug, Clone, db::FromRow)]
struct DiscordUserRow {
    id: i64,
    discord_user_id: String,
    username: Option<String>,
    full_name: Option<String>,
    role: String,
    is_allowed: bool,
}

#[derive(Debug, Clone)]
struct AccessInfo {
    role: String,
}

impl AccessInfo {
    fn is_admin(&self) -> bool {
        self.role == "admin"
    }
}

/// Result of synchronously evaluating a Discord Interaction.
/// `response` is returned immediately (within Discord's 3-second SLA).
/// `deferred` (if any) runs asynchronously and patches `@original`.
pub struct InteractionOutcome {
    pub response: Value,
    pub deferred: Option<DeferredJob>,
}

pub enum DeferredJob {
    CreateDoc {
        app_id: String,
        token: String,
        user: DiscordUser,
        /// Started from the Create Doc button: `@original` is the message that held it (already
        /// replaced by `CREATE_DOC_PENDING`), and a failure puts a "Coba lagi" button back.
        replaces_message: bool,
    },
    AdminUploadTemplate {
        app_id: String,
        token: String,
        slug: String,
        attachment: DiscordAttachment,
    },
    AdminUploadSchema {
        app_id: String,
        token: String,
        attachment: DiscordAttachment,
    },
}

pub async fn run_deferred_job(dc: &DiscordClient, job: DeferredJob) {
    match job {
        DeferredJob::CreateDoc {
            app_id,
            token,
            user,
            replaces_message,
        } => {
            if let Err(err) = exec_create_doc_deferred(dc, &app_id, &token, &user).await {
                tracing::error!(error = %err, "Deferred create_doc failed");
                let (content, rows) = create_doc_failure_reply(&err.to_string(), replaces_message);
                let _ = dc
                    .edit_interaction_response(&app_id, &token, &content, &rows)
                    .await;
            }
        }
        DeferredJob::AdminUploadTemplate {
            app_id,
            token,
            slug,
            attachment,
        } => {
            let msg = match exec_admin_upload_template(dc, &slug, &attachment).await {
                Ok(m) => m,
                Err(e) => format!("Gagal mengunggah template: {e}"),
            };
            let _ = dc
                .edit_interaction_response(&app_id, &token, &msg, &[])
                .await;
        }
        DeferredJob::AdminUploadSchema {
            app_id,
            token,
            attachment,
        } => {
            let msg = match exec_admin_upload_schema(dc, &attachment).await {
                Ok(m) => m,
                Err(e) => format!("Gagal memproses schema: {e}"),
            };
            let _ = dc
                .edit_interaction_response(&app_id, &token, &msg, &[])
                .await;
        }
    }
}

async fn check_access(settings: &BotSettings, user: &DiscordUser) -> Result<Option<AccessInfo>> {
    let existing: Option<DiscordUserRow> = db::table("discord_users")
        .filter(col("discord_user_id").eq(&user.id))
        .first()
        .await?;

    let bootstrap = settings.bootstrap_admin_discord_id.trim();
    let is_bootstrap_admin = !bootstrap.is_empty() && bootstrap == user.id;

    if let Some(row) = existing {
        // Preserve any custom name configured by Admin in the whitelist!
        // Only fill `full_name` from Discord if it is empty or still the default placeholder.
        let keep_existing_name = row
            .full_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty() && *n != "Bootstrap Admin")
            .is_some();
        if keep_existing_name {
            let _ = db::table("discord_users")
                .filter(col("id").eq(row.id))
                .update(values! {
                    username: user.username.clone(),
                    updated_at: laravel::now(),
                })
                .await;
        } else {
            let _ = db::table("discord_users")
                .filter(col("id").eq(row.id))
                .update(values! {
                    username: user.username.clone(),
                    full_name: user.full_name(),
                    updated_at: laravel::now(),
                })
                .await;
        }

        if is_bootstrap_admin {
            return Ok(Some(AccessInfo {
                role: "admin".into(),
            }));
        }
        if !row.is_allowed {
            return Ok(None);
        }
        return Ok(Some(AccessInfo { role: row.role }));
    }

    if is_bootstrap_admin {
        let now = laravel::now();
        let _ = db::table("discord_users")
            .insert(values! {
                discord_user_id: user.id.clone(),
                username: user.username.clone(),
                full_name: user.full_name(),
                role: "admin",
                is_allowed: true,
                created_at: now.clone(),
                updated_at: now,
            })
            .await;
        return Ok(Some(AccessInfo {
            role: "admin".into(),
        }));
    }

    if settings.open_access {
        return Ok(Some(AccessInfo {
            role: "user".into(),
        }));
    }

    Ok(None)
}

pub async fn handle_interaction(
    settings: &BotSettings,
    interaction: DiscordInteraction,
) -> Result<InteractionOutcome> {
    if interaction.kind == INTERACTION_PING {
        return Ok(InteractionOutcome {
            response: json!({ "type": CALLBACK_PONG }),
            deferred: None,
        });
    }

    let Some(user) = interaction.actor().cloned() else {
        return Ok(InteractionOutcome {
            response: discord::msg_response("Tidak dapat mengenali pengguna.", &[], true),
            deferred: None,
        });
    };

    let Some(access) = check_access(settings, &user).await? else {
        return Ok(InteractionOutcome {
            response: discord::msg_response(
                &format!(
                    "Maaf, akun Discord Anda belum diizinkan menggunakan bot ini.\n\nDiscord User ID Anda: `{}`\nMinta admin menjalankan:\n`/admin_allow user_id:{}`",
                    user.id, user.id
                ),
                &[],
                true,
            ),
            deferred: None,
        });
    };

    match interaction.kind {
        INTERACTION_APP_COMMAND => {
            handle_slash_command(interaction, user, access).await
        }
        INTERACTION_MESSAGE_COMPONENT => {
            handle_component(interaction, user).await
        }
        INTERACTION_MODAL_SUBMIT => {
            handle_modal_submit(interaction, user).await
        }
        _ => Ok(InteractionOutcome {
            response: discord::msg_response("Tipe interaksi tidak didukung.", &[], true),
            deferred: None,
        }),
    }
}

async fn handle_slash_command(
    interaction: DiscordInteraction,
    user: DiscordUser,
    access: AccessInfo,
) -> Result<InteractionOutcome> {
    let data = interaction.data.unwrap_or(Value::Null);
    let cmd = data["name"].as_str().unwrap_or("");
    let opts = data["options"].as_array();
    let resolved_attachments = &data["resolved"]["attachments"];

    match cmd {
        "start" => {
            let (content, select) = build_start_prompt(&user.id).await?;
            let response = match &select {
                Some(select) => discord::msg_response_select(&content, select, true),
                None => discord::msg_response(&content, &[], true),
            };
            Ok(InteractionOutcome {
                response,
                deferred: None,
            })
        }
        "help" => {
            let content = build_help_text(access.is_admin());
            Ok(InteractionOutcome {
                response: discord::msg_response(&content, &[], true),
                deferred: None,
            })
        }
        "status" => {
            let (content, rows) = build_status_prompt(&user.id).await?;
            Ok(InteractionOutcome {
                response: discord::msg_response(&content, &rows, true),
                deferred: None,
            })
        }
        "cancel" => {
            let (msg, _) = reply_parts(cancel_active_session(&user.id).await?);
            Ok(InteractionOutcome {
                response: discord::msg_response(&msg, &[], true),
                deferred: None,
            })
        }
        "upload" => {
            let caption = find_string_opt(opts, "caption");
            let mut atts = Vec::new();
            for key in ["foto1", "foto2", "foto3", "foto4", "foto5"] {
                if let Some(att) = find_attachment_opt(opts, resolved_attachments, key) {
                    atts.push(att);
                }
            }
            let (content, rows) = save_photos_for_user(
                &user.id,
                &atts,
                caption,
                interaction.channel_id.as_deref(),
                None,
            )
            .await?;
            Ok(InteractionOutcome {
                response: discord::msg_response(&content, &rows, true),
                deferred: None,
            })
        }
        "create_doc" => {
            if let Some(err_msg) = validate_ready_for_create_doc(&user.id).await? {
                return Ok(InteractionOutcome {
                    response: discord::msg_response(&err_msg, &[], true),
                    deferred: None,
                });
            }
            Ok(InteractionOutcome {
                response: discord::deferred_response(false),
                deferred: Some(DeferredJob::CreateDoc {
                    app_id: interaction.application_id,
                    token: interaction.token,
                    user,
                    replaces_message: false,
                }),
            })
        }
        "admin_users" if access.is_admin() => {
            let msg = admin_list_users_text().await?;
            Ok(InteractionOutcome {
                response: discord::msg_response(&msg, &[], true),
                deferred: None,
            })
        }
        "admin_allow" if access.is_admin() => {
            let target_id = find_string_opt(opts, "user_id").unwrap_or_default();
            let role = find_string_opt(opts, "role").unwrap_or_else(|| "user".into());
            let msg = admin_allow_user_exec(&target_id, &role).await?;
            Ok(InteractionOutcome {
                response: discord::msg_response(&msg, &[], true),
                deferred: None,
            })
        }
        "admin_revoke" if access.is_admin() => {
            let target_id = find_string_opt(opts, "user_id").unwrap_or_default();
            let msg = admin_revoke_user_exec(&target_id).await?;
            Ok(InteractionOutcome {
                response: discord::msg_response(&msg, &[], true),
                deferred: None,
            })
        }
        "admin_docs" if access.is_admin() => {
            let msg = admin_list_docs_text().await?;
            Ok(InteractionOutcome {
                response: discord::msg_response(&msg, &[], true),
                deferred: None,
            })
        }
        "admin_upload_template" if access.is_admin() => {
            let slug = find_string_opt(opts, "slug").unwrap_or_default();
            let Some(att) = find_attachment_opt(opts, resolved_attachments, "file") else {
                return Ok(InteractionOutcome {
                    response: discord::msg_response("File template wajib dilampirkan.", &[], true),
                    deferred: None,
                });
            };
            Ok(InteractionOutcome {
                response: discord::deferred_response(true),
                deferred: Some(DeferredJob::AdminUploadTemplate {
                    app_id: interaction.application_id,
                    token: interaction.token,
                    slug,
                    attachment: att,
                }),
            })
        }
        "admin_upload_schema" if access.is_admin() => {
            let Some(att) = find_attachment_opt(opts, resolved_attachments, "file") else {
                return Ok(InteractionOutcome {
                    response: discord::msg_response("File schema wajib dilampirkan.", &[], true),
                    deferred: None,
                });
            };
            Ok(InteractionOutcome {
                response: discord::deferred_response(true),
                deferred: Some(DeferredJob::AdminUploadSchema {
                    app_id: interaction.application_id,
                    token: interaction.token,
                    attachment: att,
                }),
            })
        }
        c if c.starts_with("admin_") => Ok(InteractionOutcome {
            response: discord::msg_response("Perintah ini khusus admin.", &[], true),
            deferred: None,
        }),
        _ => Ok(InteractionOutcome {
            response: discord::msg_response(
                "Perintah tidak dikenal. Gunakan `/start` atau `/help`.",
                &[],
                true,
            ),
            deferred: None,
        }),
    }
}

async fn handle_component(
    interaction: DiscordInteraction,
    user: DiscordUser,
) -> Result<InteractionOutcome> {
    let custom_id = interaction
        .data
        .as_ref()
        .and_then(|d| d["custom_id"].as_str())
        .unwrap_or("");

    if custom_id == START_SELECT_ID {
        let value = interaction
            .data
            .as_ref()
            .and_then(|d| d["values"][0].as_str())
            .unwrap_or("");
        // The ephemeral `/start` menu is replaced by the first step, so it can't be picked
        // again (a second pick would silently cancel this draft). The `!start` menu is a
        // channel message others may use too, so it stays and gets an ephemeral reply.
        let response = match start_session_for_choice(&user.id, value).await? {
            Some((content, rows)) if interaction.from_ephemeral_message() => {
                discord::update_message_response(&content, &rows)
            }
            Some((content, rows)) => discord::msg_response(&content, &rows, true),
            None => discord::msg_response(CHOICE_UNAVAILABLE, &[], true),
        };
        return Ok(InteractionOutcome {
            response,
            deferred: None,
        });
    }

    if let Some(slug) = custom_id.strip_prefix("start_doc:") {
        return Ok(component_reply(
            start_session_for_slug(&user.id, slug).await?,
        ));
    }

    if let Some(field_key) = custom_id.strip_prefix("open_field:") {
        let Some(session) = get_active_session(&user.id).await? else {
            return Ok(InteractionOutcome {
                response: discord::msg_response(
                    "Belum ada draft aktif. Gunakan `/start`.",
                    &[],
                    true,
                ),
                deferred: None,
            });
        };
        let doc_type: DocTypeRow = db::table("doc_types")
            .find_or_fail(session.doc_type_id)
            .await?;
        let schema = DocSchema::from_json(&doc_type.schema_json).map_err(lerr)?;
        if let Some(field) = schema.find_field(field_key) {
            return Ok(InteractionOutcome {
                response: discord::modal_response(
                    &format!("modal_field:{field_key}"),
                    &doc_type.name,
                    "field_value",
                    &field.label,
                    field.placeholder.as_deref(),
                    field.required,
                ),
                deferred: None,
            });
        }
    }

    // Every successful click replaces the message it sat on, so a used button can't be pressed
    // again; notices are ephemeral and leave that message as it is.
    match custom_id {
        "skip_field" => Ok(component_reply(skip_current_field(&user.id).await?)),
        "prev_section" => Ok(component_reply(move_to_section(&user.id, false).await?)),
        "next_section" => Ok(component_reply(move_to_section(&user.id, true).await?)),
        "create_doc" => {
            if let Some(err_msg) = validate_ready_for_create_doc(&user.id).await? {
                return Ok(component_reply(Err(err_msg)));
            }
            Ok(InteractionOutcome {
                response: discord::update_message_response(CREATE_DOC_PENDING, &[]),
                deferred: Some(DeferredJob::CreateDoc {
                    app_id: interaction.application_id,
                    token: interaction.token,
                    user,
                    replaces_message: true,
                }),
            })
        }
        "cancel_doc" => Ok(component_reply(cancel_active_session(&user.id).await?)),
        _ => Ok(component_reply(Err("Tombol tidak dikenal.".into()))),
    }
}

async fn handle_modal_submit(
    interaction: DiscordInteraction,
    user: DiscordUser,
) -> Result<InteractionOutcome> {
    // Only a modal opened from a message's button can update that message.
    let from_message = interaction.message.is_some();
    let data = interaction.data.unwrap_or(Value::Null);
    let custom_id = data["custom_id"].as_str().unwrap_or("");
    let Some(field_key) = custom_id.strip_prefix("modal_field:") else {
        return Ok(InteractionOutcome {
            response: discord::msg_response("Form tidak dikenal.", &[], true),
            deferred: None,
        });
    };

    let value = data["components"]
        .as_array()
        .and_then(|rows| rows.first())
        .and_then(|row| row["components"].as_array())
        .and_then(|items| items.first())
        .and_then(|item| item["value"].as_str())
        .unwrap_or("")
        .trim();

    let reply = submit_field_value(&user.id, Some(field_key), value).await?;
    if from_message {
        return Ok(component_reply(reply));
    }
    let (content, rows) = reply_parts(reply);
    Ok(InteractionOutcome {
        response: discord::msg_response(&content, &rows, true),
        deferred: None,
    })
}

/// Handle a regular DM/channel message delivered over Discord Gateway WebSocket.
/// Users can literally drag & drop screenshots directly into chat and reply plain text!
pub async fn handle_gateway_message(
    dc: &DiscordClient,
    settings: &BotSettings,
    msg: DiscordMessage,
) -> Result<()> {
    if msg.author.bot {
        return Ok(());
    }

    let Some(access) = check_access(settings, &msg.author).await? else {
        let trimmed = msg.content.trim();
        if trimmed.starts_with('!') {
            let _ = dc
                .send_channel_message(
                    &msg.channel_id,
                    &format!(
                        "Maaf, akun Discord Anda belum diizinkan.\nUser ID Anda: `{}`\nMinta admin menjalankan `/admin_allow user_id:{}`",
                        msg.author.id, msg.author.id
                    ),
                    &[],
                )
                .await;
        }
        return Ok(());
    };

    let trimmed = msg.content.trim();
    if trimmed.starts_with('!') {
        let cmd = trimmed.split_whitespace().next().unwrap_or("");
        match cmd {
            "!start" => {
                let (content, select) = build_start_prompt(&msg.author.id).await?;
                match &select {
                    Some(select) => {
                        dc.send_channel_select(&msg.channel_id, &content, select)
                            .await?
                    }
                    None => {
                        dc.send_channel_message(&msg.channel_id, &content, &[])
                            .await?;
                    }
                }
                return Ok(());
            }
            "!status" => {
                let (content, rows) = build_status_prompt(&msg.author.id).await?;
                dc.send_channel_message(&msg.channel_id, &content, &rows)
                    .await?;
                return Ok(());
            }
            "!cancel" => {
                let (text, _) = reply_parts(cancel_active_session(&msg.author.id).await?);
                dc.send_channel_message(&msg.channel_id, &text, &[])
                    .await?;
                return Ok(());
            }
            "!help" => {
                let text = build_help_text(access.is_admin());
                dc.send_channel_message(&msg.channel_id, &text, &[])
                    .await?;
                return Ok(());
            }
            "!create_doc" | "!done" => {
                if let Some(err) = validate_ready_for_create_doc(&msg.author.id).await? {
                    dc.send_channel_message(&msg.channel_id, &err, &[]).await?;
                    return Ok(());
                }
                dc.send_channel_message(
                    &msg.channel_id,
                    "Sedang memproses foto & menyusun dokumen, mohon tunggu...",
                    &[],
                )
                .await?;
                match generate_for_user(dc, &msg.author).await {
                    Ok((doc, doc_name)) => {
                        let caption = format!(
                            "**{}** selesai! ({} foto • {} • {} KB)\n`{}`",
                            doc_name,
                            doc.photo_count,
                            doc.filename,
                            doc.metrics.output_kb,
                            doc.metrics.short_summary()
                        );
                        let t_send = std::time::Instant::now();
                        let send_res = dc
                            .send_channel_file(
                                &msg.channel_id,
                                &caption,
                                &doc.filename,
                                &doc.mime_type,
                                doc.bytes,
                            )
                            .await;
                        let upload_ms = t_send.elapsed().as_millis() as i64;
                        record_upload_timing(doc.log_id, doc.metrics, upload_ms, &doc.filename)
                            .await;
                        send_res?;
                    }
                    Err(e) => {
                        dc.send_channel_message(
                            &msg.channel_id,
                            &format!("Gagal membuat dokumen:\n{e}\n\nDraft foto Anda tetap tersimpan."),
                            &[],
                        )
                        .await?;
                    }
                }
                return Ok(());
            }
            _ => {}
        }
    }

    // Handle direct image drag-and-drop attachments (supports up to 10 images per Discord message!)
    if !msg.attachments.is_empty() {
        let caption = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        let (content, rows) = save_photos_for_user(
            &msg.author.id,
            &msg.attachments,
            caption,
            Some(&msg.channel_id),
            Some(&msg.id),
        )
        .await?;
        dc.send_channel_message(&msg.channel_id, &content, &rows)
            .await?;
        return Ok(());
    }

    // Handle plain text reply during Guided field collection
    if !trimmed.is_empty() {
        if let Some(session) = get_active_session(&msg.author.id).await? {
            if session.status == STATUS_COLLECTING_FIELDS {
                let (content, rows) =
                    reply_parts(submit_field_value(&msg.author.id, None, trimmed).await?);
                dc.send_channel_message(&msg.channel_id, &content, &rows)
                    .await?;
            }
        }
    }

    Ok(())
}

// ======================= CORE DOMAIN HELPERS =======================

fn find_string_opt(opts: Option<&Vec<Value>>, name: &str) -> Option<String> {
    opts?
        .iter()
        .find(|o| o["name"].as_str() == Some(name))
        .and_then(|o| o["value"].as_str())
        .map(|s| s.to_string())
}

fn find_attachment_opt(
    opts: Option<&Vec<Value>>,
    resolved_attachments: &Value,
    name: &str,
) -> Option<DiscordAttachment> {
    let att_id = opts?
        .iter()
        .find(|o| o["name"].as_str() == Some(name))
        .and_then(|o| o["value"].as_str())?;
    let att_val = resolved_attachments.get(att_id)?;
    serde_json::from_value(att_val.clone()).ok()
}

async fn get_active_session(discord_user_id: &str) -> Result<Option<DocSessionRow>> {
    let statuses = [STATUS_COLLECTING_FIELDS, STATUS_COLLECTING_PHOTOS];
    let row = db::table("doc_sessions")
        .filter(
            col("discord_user_id").eq(discord_user_id)
                & col("status").is_in(statuses),
        )
        .order_by(col("id").desc())
        .first()
        .await?;
    Ok(row)
}

/// `/start` text plus a select menu of every active (version, template) choice; no menu when
/// there is nothing to choose.
async fn build_start_prompt(discord_user_id: &str) -> Result<(String, Option<SelectDef>)> {
    let choices = catalog::list_choices().await?;
    if choices.is_empty() {
        return Ok((
            "Belum ada tipe dokumen aktif. Tambahkan melalui Web Admin atau `/admin_upload_schema`."
                .into(),
            None,
        ));
    }

    let select = SelectDef {
        custom_id: START_SELECT_ID.into(),
        placeholder: "Pilih versi dan template dokumen".into(),
        options: choices.into_iter().map(|c| (c.label, c.id)).collect(),
    };

    let mut text = String::from(
        "Selamat datang di **DocBot**!\nPilih jenis dokumen (versi dan template) yang ingin dibuat:",
    );
    if get_active_session(discord_user_id).await?.is_some() {
        text.push_str(
            "\n\n*(Anda masih memiliki draft aktif — cek `/status` atau `/create_doc`. Memilih tipe baru akan mengganti draft lama.)*",
        );
    }
    Ok((text, Some(select)))
}

fn build_help_text(is_admin: bool) -> String {
    let mut text = String::from(
        "**Panduan DocBot (Discord):**\n\
        • `/start` (atau `!start`) — Pilih tipe dokumen & mulai draft baru\n\
        • `/upload` — Unggah 1–5 foto evidence sekaligus (+ caption opsional)\n\
        • *Mode Gateway/DM:* bisa langsung drag & drop foto ke chat!\n\
        • `/status` — Lihat progress draft & jumlah foto\n\
        • `/create_doc` — Proses semua foto & buat dokumen selesai (PDF/DOCX)\n\
        • `/cancel` — Batalkan draft aktif",
    );
    if is_admin {
        text.push_str(
            "\n\n**Perintah Admin:**\n\
            • `/admin_users` — Daftar whitelist user\n\
            • `/admin_allow` — Izinkan user Discord\n\
            • `/admin_revoke` — Cabut akses user\n\
            • `/admin_docs` — Daftar tipe dokumen\n\
            • `/admin_upload_template` — Upload file `.typ` / `.docx`\n\
            • `/admin_upload_schema` — Upload file `.yaml` / `.json`",
        );
    }
    text
}

/// Old `start_doc:<slug>` button: start a draft on that version without pinning a template, so
/// generation uses the newest active one.
async fn start_session_for_slug(discord_user_id: &str, slug: &str) -> Result<StepReply> {
    let unavailable = || Err("Tipe dokumen tidak ditemukan atau nonaktif.".to_string());
    let doc_type_id: Option<i64> = db::table("doc_types")
        .filter(col("slug").eq(slug) & col("is_active").eq(true))
        .value("id")
        .await?;
    let Some(doc_type_id) = doc_type_id else {
        return Ok(unavailable());
    };
    match catalog::start_session(discord_user_id, doc_type_id, None).await? {
        StartOutcome::Started {
            doc_type,
            schema,
            status,
            step_key,
        } => {
            let title = session_title(&doc_type, None).await?;
            Ok(Ok(render_step_prompt(
                &title,
                &schema,
                status,
                step_key.as_deref(),
            )))
        }
        StartOutcome::Unavailable => Ok(unavailable()),
    }
}

/// Choice from the `/start` menu (`pilih:<doc_type_id>:<template_id>`): start a draft pinned to
/// that template, with the version and template label in the prompt title. `None` when the
/// choice is no longer available.
async fn start_session_for_choice(
    discord_user_id: &str,
    choice: &str,
) -> Result<Option<(String, Vec<Vec<ButtonDef>>)>> {
    let Some((doc_type_id, template_id)) = catalog::parse_choice_id(choice) else {
        return Ok(None);
    };
    match catalog::start_session(discord_user_id, doc_type_id, Some(template_id)).await? {
        StartOutcome::Started {
            doc_type,
            schema,
            status,
            step_key,
        } => {
            let title = session_title(&doc_type, Some(template_id)).await?;
            Ok(Some(render_step_prompt(
                &title,
                &schema,
                status,
                step_key.as_deref(),
            )))
        }
        StartOutcome::Unavailable => Ok(None),
    }
}

/// `<name> v<version> · <template label>` for the template a session renders with (the pinned
/// one, else the newest active one); `<name> v<version>` when there is none.
async fn session_title(doc_type: &DocTypeRow, template_id: Option<i64>) -> Result<String> {
    let tpl_format = OutputFormat::from_str_loose(&doc_type.output_format).template_format();
    let template = catalog::template_for_session(doc_type.id, tpl_format, template_id).await?;
    Ok(match template {
        Some(t) => {
            let label = t
                .label
                .unwrap_or_else(|| catalog::label_from_filename(&t.filename));
            catalog::choice_label(&doc_type.name, doc_type.version, &label)
        }
        None => format!("{} v{}", doc_type.name, doc_type.version),
    })
}

/// `title` is the session's [`session_title`], so every step names the version and template.
fn render_step_prompt(
    title: &str,
    schema: &DocSchema,
    status: &str,
    step_key: Option<&str>,
) -> (String, Vec<Vec<ButtonDef>>) {
    if status == STATUS_COLLECTING_FIELDS {
        if let Some(key) = step_key {
            if let Some(field) = schema.find_field(key) {
                let req_tag = if field.required {
                    " (wajib)"
                } else {
                    " (opsional)"
                };
                let mut msg = format!(
                    "**[{}]**\nMasukkan data: **{}**{}",
                    title, field.label, req_tag
                );
                if let Some(ph) = &field.placeholder {
                    if !ph.trim().is_empty() {
                        msg.push_str(&format!("\n{ph}"));
                    }
                }
                msg.push_str("\n\n*Klik tombol di bawah untuk mengisi lewat form modal, atau ketik langsung di chat (jika mode Gateway aktif).*");

                let mut row1 = vec![ButtonDef::primary(
                    format!("Isi: {}", field.label),
                    format!("open_field:{}", field.key),
                )];
                if !field.required {
                    row1.push(ButtonDef::secondary("Lewati (Skip)", "skip_field"));
                }
                let row2 = vec![ButtonDef::danger("Batalkan Draft", "cancel_doc")];
                return (msg, vec![row1, row2]);
            }
        }
    }

    if let Some(sec_key) = step_key {
        if let Some(sec) = schema.find_section(sec_key) {
            let min_info = if sec.min_photos > 0 {
                format!("minimal {} foto", sec.min_photos)
            } else {
                "opsional".into()
            };
            let mut msg = format!(
                "**[{}]**\nSilakan unggah foto untuk bagian:\n• **{}** ({})",
                title, sec.label, min_info
            );
            if let Some(desc) = &sec.description {
                if !desc.trim().is_empty() {
                    msg.push_str(&format!("\n{desc}"));
                }
            }
            msg.push_str(
                "\n\nGunakan `/upload` (bisa 1–5 foto sekaligus), atau langsung drag & drop foto ke DM/channel jika mode Gateway aktif.",
            );

            let prev_exists = session_machine::prev_photo_section(schema, Some(sec_key)).is_some();
            let next_exists = session_machine::next_photo_section(schema, Some(sec_key)).is_some();
            let mut rows = Vec::new();
            let mut nav_row = Vec::new();
            if prev_exists {
                nav_row.push(ButtonDef::secondary("Bagian Sebelumnya", "prev_section"));
            }
            if next_exists {
                nav_row.push(ButtonDef::primary(
                    "Lanjut Bagian Berikutnya",
                    "next_section",
                ));
            }
            if !nav_row.is_empty() {
                rows.push(nav_row);
            }
            rows.push(vec![
                ButtonDef::success("Create Doc Sekarang", "create_doc"),
                ButtonDef::danger("Batalkan", "cancel_doc"),
            ]);
            return (msg, rows);
        }
    }

    let msg = format!(
        "**[{}]**\nSilakan unggah foto-foto Anda dengan `/upload` (atau langsung drag & drop di mode Gateway).\nSetelah selesai, klik **Create Doc** atau ketik `/create_doc`.",
        title
    );
    (
        msg,
        vec![vec![
            ButtonDef::success("Create Doc", "create_doc"),
            ButtonDef::danger("Batalkan", "cancel_doc"),
        ]],
    )
}

async fn submit_field_value(
    discord_user_id: &str,
    expected_key: Option<&str>,
    value: &str,
) -> Result<StepReply> {
    let Some(session) = get_active_session(discord_user_id).await? else {
        return Ok(Err("Belum ada draft aktif. Gunakan `/start`.".into()));
    };
    let doc_type: DocTypeRow = db::table("doc_types")
        .find_or_fail(session.doc_type_id)
        .await?;
    let schema = DocSchema::from_json(&doc_type.schema_json).map_err(lerr)?;

    let field_key = expected_key
        .map(|s| s.to_string())
        .or_else(|| session.current_step_key.clone());
    let Some(current_key) = field_key else {
        return Ok(Err("Tidak ada field aktif.".into()));
    };
    let required = schema.find_field(&current_key).is_some_and(|f| f.required);
    if required && value.trim().is_empty() {
        return Ok(Err("Field ini wajib diisi.".into()));
    }

    let mut fields: BTreeMap<String, String> =
        serde_json::from_str(&session.fields_data).unwrap_or_default();
    if !value.trim().is_empty() {
        fields.insert(current_key.clone(), value.trim().to_string());
    }
    let fields_json = serde_json::to_string(&fields).map_err(lerr)?;

    let (next_status, next_step) = session_machine::advance_after_field(&schema, &current_key);
    db::table("doc_sessions")
        .filter(col("id").eq(session.id))
        .update(values! {
            fields_data: fields_json,
            status: next_status,
            current_step_key: next_step.clone(),
            updated_at: laravel::now(),
        })
        .await?;

    let title = session_title(&doc_type, session.template_id).await?;
    Ok(Ok(render_step_prompt(
        &title,
        &schema,
        next_status,
        next_step.as_deref(),
    )))
}

async fn skip_current_field(discord_user_id: &str) -> Result<StepReply> {
    let Some(session) = get_active_session(discord_user_id).await? else {
        return Ok(Err("Belum ada draft aktif.".into()));
    };
    let doc_type: DocTypeRow = db::table("doc_types")
        .find_or_fail(session.doc_type_id)
        .await?;
    let schema = DocSchema::from_json(&doc_type.schema_json).map_err(lerr)?;
    let Some(current_key) = session.current_step_key.clone() else {
        return Ok(Err("Tidak ada field aktif.".into()));
    };

    if schema
        .find_field(&current_key)
        .map(|f| f.required)
        .unwrap_or(false)
    {
        return Ok(Err("Field ini wajib diisi dan tidak bisa dilewati.".into()));
    }

    let (next_status, next_step) = session_machine::advance_after_field(&schema, &current_key);
    db::table("doc_sessions")
        .filter(col("id").eq(session.id))
        .update(values! {
            status: next_status,
            current_step_key: next_step.clone(),
            updated_at: laravel::now(),
        })
        .await?;

    let title = session_title(&doc_type, session.template_id).await?;
    Ok(Ok(render_step_prompt(
        &title,
        &schema,
        next_status,
        next_step.as_deref(),
    )))
}

async fn move_to_section(discord_user_id: &str, forward: bool) -> Result<StepReply> {
    let Some(session) = get_active_session(discord_user_id).await? else {
        return Ok(Err("Belum ada draft aktif.".into()));
    };
    let doc_type: DocTypeRow = db::table("doc_types")
        .find_or_fail(session.doc_type_id)
        .await?;
    let schema = DocSchema::from_json(&doc_type.schema_json).map_err(lerr)?;

    let target = if forward {
        session_machine::next_photo_section(&schema, session.current_step_key.as_deref())
    } else {
        session_machine::prev_photo_section(&schema, session.current_step_key.as_deref())
    };
    if let Some(sec_key) = target {
        db::table("doc_sessions")
            .filter(col("id").eq(session.id))
            .update(values! {
                status: STATUS_COLLECTING_PHOTOS,
                current_step_key: sec_key.clone(),
                updated_at: laravel::now(),
            })
            .await?;
        let title = session_title(&doc_type, session.template_id).await?;
        Ok(Ok(render_step_prompt(
            &title,
            &schema,
            STATUS_COLLECTING_PHOTOS,
            Some(&sec_key),
        )))
    } else {
        Ok(Err(
            "Tidak ada bagian lain di arah tersebut. Tekan **Create Doc** pada pesan langkah untuk membuat dokumen."
                .into(),
        ))
    }
}

async fn save_photos_for_user(
    discord_user_id: &str,
    attachments: &[DiscordAttachment],
    caption: Option<String>,
    channel_id: Option<&str>,
    message_id: Option<&str>,
) -> Result<(String, Vec<Vec<ButtonDef>>)> {
    let Some(session) = get_active_session(discord_user_id).await? else {
        return Ok((
            "Belum ada draft dokumen aktif. Gunakan `/start` terlebih dahulu sebelum mengirim foto."
                .into(),
            Vec::new(),
        ));
    };

    let image_atts: Vec<&DiscordAttachment> = attachments.iter().filter(|a| a.is_image()).collect();
    if image_atts.is_empty() {
        return Ok((
            "Tidak ada file gambar valid (PNG/JPG/WEBP) yang terdeteksi.".into(),
            Vec::new(),
        ));
    }

    let doc_type: DocTypeRow = db::table("doc_types")
        .find_or_fail(session.doc_type_id)
        .await?;
    let schema = DocSchema::from_json(&doc_type.schema_json).map_err(lerr)?;

    let total_existing = db::table("session_photos")
        .filter(col("session_id").eq(session.id))
        .count()
        .await? as usize;

    let remaining = schema
        .image_rules
        .max_photos_per_doc
        .saturating_sub(total_existing);
    if remaining == 0 {
        return Ok((
            format!(
                "Batas maksimum foto tercapai ({} foto). Gunakan `/create_doc` untuk menyelesaikan.",
                schema.image_rules.max_photos_per_doc
            ),
            vec![vec![ButtonDef::success("Create Doc", "create_doc")]],
        ));
    }

    let section_key = if session.status == STATUS_COLLECTING_PHOTOS {
        session.current_step_key.clone()
    } else {
        schema.photo_sections.first().map(|s| s.key.clone())
    };

    let t_save = std::time::Instant::now();
    let mut saved = 0usize;
    let now = laravel::now();
    for att in image_atts.into_iter().take(remaining) {
        saved += 1;
        db::table("session_photos")
            .insert(values! {
                session_id: session.id,
                section_key: section_key.clone(),
                attachment_url: att.url.clone(),
                attachment_id: att.id.clone(),
                channel_id: channel_id.map(|s| s.to_string()),
                message_id: message_id.map(|s| s.to_string()),
                caption: caption.clone(),
                sort_order: (total_existing + saved) as i32,
                created_at: now.clone(),
                updated_at: now.clone(),
            })
            .await?;
    }
    tracing::info!(
        session_id = session.id,
        discord_user_id,
        saved,
        total_now = total_existing + saved,
        save_ms = t_save.elapsed().as_millis() as i64,
        "Saved photo references to draft session"
    );

    let total_now = total_existing + saved;
    let prev_exists =
        session_machine::prev_photo_section(&schema, section_key.as_deref()).is_some();
    let next_exists =
        session_machine::next_photo_section(&schema, section_key.as_deref()).is_some();
    let mut rows = Vec::new();
    let mut nav_row = Vec::new();
    if prev_exists {
        nav_row.push(ButtonDef::secondary("Bagian Sebelumnya", "prev_section"));
    }
    if next_exists {
        nav_row.push(ButtonDef::primary(
            "Lanjut Bagian Berikutnya",
            "next_section",
        ));
    }
    if !nav_row.is_empty() {
        rows.push(nav_row);
    }
    rows.push(vec![
        ButtonDef::success("Create Doc", "create_doc"),
        ButtonDef::danger("Batalkan", "cancel_doc"),
    ]);

    let sec_label = section_key
        .as_deref()
        .and_then(|k| schema.find_section(k))
        .map(|s| format!(" **[{}]**", s.label))
        .unwrap_or_default();

    Ok((
        format!(
            "{saved} foto tersimpan{sec_label} (total draft: **{total_now}** foto). Kirim lagi atau klik **Create Doc**."
        ),
        rows,
    ))
}

async fn build_status_prompt(discord_user_id: &str) -> Result<(String, Vec<Vec<ButtonDef>>)> {
    let Some(session) = get_active_session(discord_user_id).await? else {
        return Ok((
            "Tidak ada draft aktif saat ini. Gunakan `/start` untuk mulai.".into(),
            Vec::new(),
        ));
    };
    let doc_type: DocTypeRow = db::table("doc_types")
        .find_or_fail(session.doc_type_id)
        .await?;
    let schema = DocSchema::from_json(&doc_type.schema_json).map_err(lerr)?;
    let fields: BTreeMap<String, String> =
        serde_json::from_str(&session.fields_data).unwrap_or_default();
    let photos: Vec<SessionPhotoRow> = db::table("session_photos")
        .filter(col("session_id").eq(session.id))
        .get()
        .await?;

    let title = session_title(&doc_type, session.template_id).await?;
    let mut msg = format!(
        "**Status Draft:** {} ({})\nMode: `{}`\n",
        title,
        doc_type.output_format.to_ascii_uppercase(),
        doc_type.input_mode
    );
    if !schema.fields.is_empty() {
        msg.push_str("\n**Metadata:**\n");
        for f in &schema.fields {
            let val = fields.get(&f.key).map(|s| s.as_str()).unwrap_or("-");
            msg.push_str(&format!("• {}: {}\n", f.label, val));
        }
    }
    msg.push_str(&format!("\n**Total Foto:** {}\n", photos.len()));
    for s in &schema.photo_sections {
        let c = photos
            .iter()
            .filter(|p| p.section_key.as_deref() == Some(s.key.as_str()))
            .count();
        msg.push_str(&format!("• {}: {} foto (min {})\n", s.label, c, s.min_photos));
    }

    Ok((
        msg,
        vec![vec![
            ButtonDef::success("Create Doc", "create_doc"),
            ButtonDef::danger("Batalkan", "cancel_doc"),
        ]],
    ))
}

/// `Ok` (no buttons) when a draft was cancelled, `Err` when there was none.
async fn cancel_active_session(discord_user_id: &str) -> Result<StepReply> {
    let statuses = [STATUS_COLLECTING_FIELDS, STATUS_COLLECTING_PHOTOS];
    let updated = db::table("doc_sessions")
        .filter(
            col("discord_user_id").eq(discord_user_id)
                & col("status").is_in(statuses),
        )
        .update(values! {
            status: STATUS_CANCELLED,
            updated_at: laravel::now(),
        })
        .await?;
    Ok(if updated > 0 {
        Ok((
            "Draft aktif telah dibatalkan. Gunakan `/start` untuk mulai baru.".into(),
            Vec::new(),
        ))
    } else {
        Err("Tidak ada draft aktif yang perlu dibatalkan.".into())
    })
}

async fn validate_ready_for_create_doc(discord_user_id: &str) -> Result<Option<String>> {
    let Some(session) = get_active_session(discord_user_id).await? else {
        return Ok(Some(
            "Belum ada draft aktif. Gunakan `/start` terlebih dahulu.".into(),
        ));
    };
    let doc_type: DocTypeRow = db::table("doc_types")
        .find_or_fail(session.doc_type_id)
        .await?;
    let schema = DocSchema::from_json(&doc_type.schema_json).map_err(lerr)?;
    let input_mode = InputMode::from_str_loose(&doc_type.input_mode);
    let fields: BTreeMap<String, String> =
        serde_json::from_str(&session.fields_data).unwrap_or_default();

    let missing_fields = session_machine::missing_required_fields(input_mode, &schema, &fields);
    if !missing_fields.is_empty() {
        let labels: Vec<&str> = missing_fields.iter().map(|f| f.label.as_str()).collect();
        return Ok(Some(format!(
            "Masih ada data wajib yang belum diisi: **{}**\nSilakan lengkapi terlebih dahulu.",
            labels.join(", ")
        )));
    }

    let photos: Vec<SessionPhotoRow> = db::table("session_photos")
        .filter(col("session_id").eq(session.id))
        .get()
        .await?;
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for p in &photos {
        if let Some(k) = &p.section_key {
            *counts.entry(k.clone()).or_default() += 1;
        }
    }
    let photo_errs =
        session_machine::missing_required_photos(input_mode, &schema, &counts, photos.len());
    if !photo_errs.is_empty() {
        return Ok(Some(format!(
            "Belum bisa membuat dokumen:\n{}",
            photo_errs.join("\n")
        )));
    }
    Ok(None)
}

async fn resolve_creator_info(user: &DiscordUser) -> crate::services::typst_gen::CreatorInfo {
    let row: Option<DiscordUserRow> = db::table("discord_users")
        .filter(col("discord_user_id").eq(&user.id))
        .first()
        .await
        .ok()
        .flatten();

    if let Some(r) = row {
        let whitelist_name = r
            .full_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty() && *n != "Bootstrap Admin")
            .map(|s| s.to_string());
        let display_name = whitelist_name.unwrap_or_else(|| user.display_name());
        let username = r
            .username
            .filter(|u| !u.trim().is_empty())
            .unwrap_or_else(|| user.username.clone());
        crate::services::typst_gen::CreatorInfo {
            discord_id: r.discord_user_id,
            display_name,
            username,
            role: r.role,
        }
    } else {
        crate::services::typst_gen::CreatorInfo {
            discord_id: user.id.clone(),
            display_name: user.display_name(),
            username: user.username.clone(),
            role: "user".into(),
        }
    }
}

async fn generate_for_user(
    dc: &DiscordClient,
    user: &DiscordUser,
) -> Result<(crate::services::doc_service::GeneratedDocument, String)> {
    let session = get_active_session(&user.id)
        .await?
        .ok_or_else(|| laravel::Error::msg("Draft aktif tidak ditemukan."))?;
    let doc_type: DocTypeRow = db::table("doc_types")
        .find_or_fail(session.doc_type_id)
        .await?;
    let schema = DocSchema::from_json(&doc_type.schema_json).map_err(lerr)?;
    let creator = resolve_creator_info(user).await;

    db::table("doc_sessions")
        .filter(col("id").eq(session.id))
        .update(values! {
            status: STATUS_GENERATING,
            updated_at: laravel::now(),
        })
        .await?;

    match generate_document_for_session(dc, &session, &doc_type, &schema, &creator).await
    {
        Ok(doc) => {
            db::table("doc_sessions")
                .filter(col("id").eq(session.id))
                .update(values! {
                    status: STATUS_COMPLETED,
                    updated_at: laravel::now(),
                })
                .await?;
            Ok((doc, doc_type.name))
        }
        Err(err) => {
            let msg = format!("{err}");
            log_generation_error(
                session.id,
                &user.id,
                &doc_type.slug,
                &doc_type.output_format,
                &msg,
            )
            .await;
            db::table("doc_sessions")
                .filter(col("id").eq(session.id))
                .update(values! {
                    status: STATUS_COLLECTING_PHOTOS,
                    updated_at: laravel::now(),
                })
                .await?;
            Err(err)
        }
    }
}

async fn exec_create_doc_deferred(
    dc: &DiscordClient,
    app_id: &str,
    token: &str,
    user: &DiscordUser,
) -> Result<()> {
    let (doc, doc_name) = generate_for_user(dc, user).await?;
    let caption = format!(
        "**{}** selesai! ({} foto • {} • {} KB)\n`{}`",
        doc_name,
        doc.photo_count,
        doc.filename,
        doc.metrics.output_kb,
        doc.metrics.short_summary()
    );
    let t_send = std::time::Instant::now();
    let send_res = dc
        .edit_interaction_with_file(
            app_id,
            token,
            &caption,
            &doc.filename,
            &doc.mime_type,
            doc.bytes,
        )
        .await;
    let upload_ms = t_send.elapsed().as_millis() as i64;
    record_upload_timing(doc.log_id, doc.metrics, upload_ms, &doc.filename).await;
    send_res
}

// ======================= ADMIN COMMANDS =======================

async fn admin_list_users_text() -> Result<String> {
    let users: Vec<DiscordUserRow> = db::table("discord_users")
        .order_by(col("id").asc())
        .get()
        .await?;
    if users.is_empty() {
        return Ok("Whitelist user masih kosong.".into());
    }
    let mut lines = vec!["**Daftar User Whitelist Discord:**".to_string()];
    for u in users {
        let status = if u.is_allowed { "aktif" } else { "diblokir" };
        lines.push(format!(
            "• `{}` — role: `{}` ({status})",
            u.discord_user_id, u.role
        ));
    }
    Ok(lines.join("\n"))
}

async fn admin_allow_user_exec(discord_id: &str, role: &str) -> Result<String> {
    let id = discord_id.trim();
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return Ok("Discord User ID harus berupa angka (snowflake).".into());
    }
    let role = if role == "admin" { "admin" } else { "user" };
    let now = laravel::now();
    let exists = db::table("discord_users")
        .filter(col("discord_user_id").eq(id))
        .exists()
        .await?;
    if exists {
        db::table("discord_users")
            .filter(col("discord_user_id").eq(id))
            .update(values! { role: role, is_allowed: true, updated_at: now })
            .await?;
    } else {
        db::table("discord_users")
            .insert(values! {
                discord_user_id: id,
                username: Option::<String>::None,
                full_name: Option::<String>::None,
                role: role,
                is_allowed: true,
                created_at: now.clone(),
                updated_at: now,
            })
            .await?;
    }
    Ok(format!("User `{id}` diizinkan dengan role `{role}`."))
}

async fn admin_revoke_user_exec(discord_id: &str) -> Result<String> {
    let id = discord_id.trim();
    let updated = db::table("discord_users")
        .filter(col("discord_user_id").eq(id))
        .update(values! { is_allowed: false, updated_at: laravel::now() })
        .await?;
    if updated > 0 {
        Ok(format!("Akses user `{id}` dicabut."))
    } else {
        Ok("User ID tidak ditemukan di whitelist.".into())
    }
}

async fn admin_list_docs_text() -> Result<String> {
    let docs: Vec<DocTypeRow> = db::table("doc_types")
        .order_by(col("id").asc())
        .get()
        .await?;
    if docs.is_empty() {
        return Ok("Belum ada tipe dokumen.".into());
    }
    let mut lines = vec!["**Tipe Dokumen Terdaftar:**".to_string()];
    for d in docs {
        let st = if d.is_active { "aktif" } else { "nonaktif" };
        lines.push(format!(
            "• `{}` ({}) — format: `{}`, mode: `{}` [{st}]",
            d.slug, d.name, d.output_format, d.input_mode
        ));
    }
    Ok(lines.join("\n"))
}

async fn exec_admin_upload_template(
    dc: &DiscordClient,
    slug: &str,
    attachment: &DiscordAttachment,
) -> Result<String> {
    let lower = attachment.filename.to_ascii_lowercase();
    let tpl_format = if lower.ends_with(".docx") {
        "docx"
    } else if lower.ends_with(".typ") {
        "typst"
    } else {
        return Ok("Format file harus `.typ` (PDF) atau `.docx` (Word).".into());
    };

    let Some(doc_type): Option<DocTypeRow> = db::table("doc_types")
        .filter(col("slug").eq(slug.trim()))
        .first()
        .await?
    else {
        return Ok(format!("Tipe dokumen `{slug}` tidak ditemukan."));
    };

    let label = discord_upload_label(doc_type.id, tpl_format, &attachment.filename).await?;

    let bytes = dc
        .download_attachment(&attachment.url, None, None, None)
        .await?;
    let (_, version) =
        save_new_template(doc_type.id, &attachment.filename, tpl_format, &label, bytes).await?;
    let out_fmt = if tpl_format == "docx" {
        OutputFormat::Docx
    } else {
        OutputFormat::Pdf
    };
    db::table("doc_types")
        .filter(col("id").eq(doc_type.id))
        .update(values! {
            output_format: out_fmt.as_str(),
            updated_at: laravel::now(),
        })
        .await?;

    Ok(format!(
        "Template `{}` (v{version}, format `{tpl_format}`) berhasil diaktifkan untuk dokumen `{slug}`.",
        attachment.filename
    ))
}

async fn exec_admin_upload_schema(
    dc: &DiscordClient,
    attachment: &DiscordAttachment,
) -> Result<String> {
    let bytes = dc
        .download_attachment(&attachment.url, None, None, None)
        .await?;
    let raw = String::from_utf8(bytes).map_err(lerr)?;
    let cfg = PortableDocConfig::from_json_or_yaml(&raw).map_err(lerr)?;
    let schema_json = cfg.schema.to_json_pretty().map_err(lerr)?;
    let now = laravel::now();

    let existing: Option<DocTypeRow> = db::table("doc_types")
        .filter(col("slug").eq(&cfg.slug))
        .first()
        .await?;
    let action = if let Some(row) = existing {
        db::table("doc_types")
            .filter(col("id").eq(row.id))
            .update(values! {
                name: cfg.name.clone(),
                description: cfg.description.unwrap_or_default(),
                output_format: cfg.output_format.as_str(),
                input_mode: cfg.input_mode.as_str(),
                schema_json: schema_json,
                updated_at: now,
            })
            .await?;
        "diperbarui"
    } else {
        db::table("doc_types")
            .insert(values! {
                slug: cfg.slug.clone(),
                name: cfg.name.clone(),
                description: cfg.description.unwrap_or_default(),
                output_format: cfg.output_format.as_str(),
                input_mode: cfg.input_mode.as_str(),
                schema_json: schema_json,
                is_active: true,
                family: cfg.slug.clone(),
                version: 1,
                created_at: now.clone(),
                updated_at: now,
            })
            .await?;
        "dibuat"
    };

    Ok(format!(
        "Tipe dokumen `{}` ({}) berhasil {action}! Pastikan template aktif sudah diunggah via `/admin_upload_template slug:{}`.",
        cfg.slug, cfg.name, cfg.slug
    ))
}

/// Label for a template uploaded with `/admin_upload_template`, which has no label option: the
/// label of the latest active template of this format (so the upload replaces it), or the
/// filename without extension when there is none yet.
pub async fn discord_upload_label(
    doc_type_id: i64,
    tpl_format: &str,
    filename: &str,
) -> Result<String> {
    let latest_label: Option<Option<String>> = db::table("doc_templates")
        .filter(
            col("doc_type_id").eq(doc_type_id)
                & col("format").eq(tpl_format)
                & col("is_active").eq(true),
        )
        .order_by(col("version").desc())
        .order_by(col("id").desc())
        .value("label")
        .await?;
    Ok(latest_label
        .flatten()
        .unwrap_or_else(|| label_from_filename(filename)))
}

/// Template label derived from a filename (moved to the platform-neutral catalog).
pub use crate::services::catalog::label_from_filename;

/// Store a new active template and return `(template_id, version)`. Only active templates with
/// the same doc type, format, and label are deactivated, so templates with other labels stay
/// selectable.
pub async fn save_new_template(
    doc_type_id: i64,
    filename: &str,
    tpl_format: &str,
    label: &str,
    bytes: Vec<u8>,
) -> Result<(i64, i32)> {
    let latest_ver: Option<i32> = db::table("doc_templates")
        .filter(col("doc_type_id").eq(doc_type_id) & col("format").eq(tpl_format))
        .order_by(col("version").desc())
        .value("version")
        .await?;
    let next_ver = latest_ver.unwrap_or(0) + 1;
    let now = laravel::now();

    db::table("doc_templates")
        .filter(
            col("doc_type_id").eq(doc_type_id)
                & col("format").eq(tpl_format)
                & col("label").eq(label),
        )
        .update(values! { is_active: false, updated_at: now.clone() })
        .await?;

    let template_id: i64 = db::table("doc_templates")
        .insert_get_id(
            values! {
                doc_type_id: doc_type_id,
                version: next_ver,
                filename: filename,
                format: tpl_format,
                content_bytes: bytes,
                is_active: true,
                label: label,
                created_at: now.clone(),
                updated_at: now,
            },
            "id",
        )
        .await?;

    Ok((template_id, next_ver))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_doc_failure_from_button_offers_retry() {
        let (content, rows) = create_doc_failure_reply("Typst error", true);
        assert!(
            content.contains("Gagal membuat dokumen: Typst error"),
            "{content}"
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].len(), 1);
        assert_eq!(rows[0][0].label, "Coba lagi");
        assert_eq!(rows[0][0].custom_id, "create_doc");
        assert_eq!(rows[0][0].style, discord::BTN_SUCCESS);

        // `/create_doc` made a new message; no button there, as before.
        let (content, rows) = create_doc_failure_reply("Typst error", false);
        assert_eq!(content, "Gagal membuat dokumen: Typst error");
        assert!(rows.is_empty());
    }
}
