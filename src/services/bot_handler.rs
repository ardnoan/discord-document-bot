//! Adaptor Discord untuk alur inti di [`flow`]: slash command, tombol, form, dan pesan Gateway.
//!
//! Pesan ephemeral hanya dilihat pemiliknya, jadi klik selalu menggantinya. Pesan Gateway dilihat
//! semua orang di channel; tombolnya terikat pada draft pemiliknya, dan hanya klik pemilik yang
//! menggantinya.

use std::time::Duration;

use laravel::Result;
use laravel::db::{self, col, values};
use serde_json::{Value, json};

use crate::config::services::BotSettings;
use crate::domain::lang::{pick, tr};
use crate::domain::schema::{DocSchema, OutputFormat, PortableDocConfig};
use crate::domain::session_machine::STATUS_COLLECTING_FIELDS;
use crate::services::discord::{
    self, CALLBACK_PONG, DiscordAttachment, DiscordClient, DiscordInteraction, DiscordMessage,
    DiscordUser, FileMessage, INTERACTION_APP_COMMAND, INTERACTION_MESSAGE_COMPONENT,
    INTERACTION_MODAL_SUBMIT, INTERACTION_PING,
};
use crate::services::doc_service::{DocSessionRow, DocTypeRow};
use crate::services::flow::{
    self, AccessInfo, CHOICE_UNAVAILABLE, CREATE_DOC_DONE, CREATE_DOC_PENDING, CreateDocClaim,
    CreateDocFailure, IncomingPhoto, Pressed, START_SELECT_ID, STEP_STALE, StepReply, WhitelistRow,
    build_start_prompt, build_status_prompt, cancel_active_session, check_access,
    claim_for_create_doc, create_doc_failure_reply, get_active_session, is_current_field, lerr,
    release_claim, reply_parts, start_session_for_choice, submit_field_value,
};
use crate::services::photo_file::{self, Skipped};
use crate::services::ui::{ButtonDef, ButtonRows, SelectDef};

/// Reply to a button, or to a modal opened from one. The next step replaces the bot's own
/// ephemeral message (type 7) when `replace_source`; a public channel message (Gateway prompts,
/// `!status`) is shared, so the clicker gets the next step as an ephemeral message instead.
/// A notice is always ephemeral.
fn step_reply(reply: StepReply, replace_source: bool) -> InteractionOutcome {
    let response = match reply {
        Ok((content, rows)) if replace_source => discord::update_message_response(&content, &rows),
        Ok((content, rows)) => discord::msg_response(&content, &rows, true),
        Err(notice) => discord::msg_response(&notice, &[], true),
    };
    InteractionOutcome {
        response,
        deferred: None,
    }
}

/// Result of synchronously evaluating a Discord Interaction.
/// `response` is returned immediately (within Discord's 3-second SLA).
/// `deferred` (if any) runs asynchronously, once Discord has `response`, and patches `@original`.
pub struct InteractionOutcome {
    pub response: Value,
    pub deferred: Option<DeferredJob>,
}

/// How long to keep trying to show a result while Discord limits the bot. Interaction tokens
/// work for 15 minutes.
const RESULT_PATIENCE: Duration = Duration::from_secs(5 * 60);
/// Shorter for a failure, which can also go to the channel.
const FAILURE_PATIENCE: Duration = Duration::from_secs(20);

/// Longest `custom_id` Discord accepts.
const MAX_CUSTOM_ID: usize = 100;

struct InteractionTarget<'a> {
    app_id: &'a str,
    token: &'a str,
    channel_id: Option<&'a str>,
}

pub enum DeferredJob {
    CreateDoc {
        app_id: String,
        token: String,
        /// Where the result goes when Discord refuses answers to the interaction.
        channel_id: Option<String>,
        user: DiscordUser,
        claim: CreateDocClaim,
        /// Started from the Create Doc button: `@original` is the message shown for the click
        /// (showing `CREATE_DOC_PENDING`). The file goes out as a public followup and
        /// `@original` becomes `CREATE_DOC_DONE`; a failure puts a "Coba lagi" button there.
        /// Otherwise (`/create_doc`) `@original` is the public deferred reply and gets the file.
        from_button: bool,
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

/// For a job whose interaction callback never reached Discord: nobody will see its result, so
/// it is not run, and a claimed draft goes back to collecting.
pub async fn abandon_deferred_job(job: DeferredJob) {
    if let DeferredJob::CreateDoc { claim, .. } = job {
        if !release_claim(&claim).await {
            tracing::warn!(
                session_id = claim.session_id,
                "Could not release abandoned create_doc draft"
            );
        }
    }
}

/// `false` when the user will not see it.
async fn edit_original_or_warn(
    dc: &DiscordClient,
    app_id: &str,
    token: &str,
    content: &str,
    rows: &[Vec<ButtonDef>],
    patience: Duration,
) -> bool {
    let edited = dc
        .edit_interaction_response(app_id, token, content, rows, patience)
        .await;
    if let Err(err) = &edited {
        tracing::warn!(error = %err, "Editing the interaction's @original failed");
    }
    edited.is_ok()
}

pub async fn run_deferred_job(dc: &DiscordClient, job: DeferredJob) {
    match job {
        DeferredJob::CreateDoc {
            app_id,
            token,
            channel_id,
            user,
            claim,
            from_button,
        } => {
            let target = InteractionTarget {
                app_id: &app_id,
                token: &token,
                channel_id: channel_id.as_deref(),
            };
            if let Err(failure) =
                exec_create_doc_deferred(dc, &target, &user, &claim, from_button).await
            {
                tracing::error!(
                    error = %failure.message,
                    retryable = failure.retryable,
                    "Deferred create_doc failed"
                );
                let (content, rows) = create_doc_failure_reply(
                    &failure.message,
                    from_button,
                    failure.retryable,
                    claim.session_id,
                );
                let shown =
                    edit_original_or_warn(dc, &app_id, &token, &content, &rows, FAILURE_PATIENCE)
                        .await;
                // Otherwise the user would wait forever in front of `CREATE_DOC_PENDING`.
                if let (false, Some(channel_id)) = (shown, &channel_id)
                    && let Err(err) = dc.send_channel_message(channel_id, &content, &rows).await
                {
                    tracing::warn!(error = %err, "The user was not told that create_doc failed");
                }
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
                Err(e) => tr!("Could not upload the template: {e}", "Gagal mengunggah template: {e}"),
            };
            edit_original_or_warn(dc, &app_id, &token, &msg, &[], RESULT_PATIENCE).await;
        }
        DeferredJob::AdminUploadSchema {
            app_id,
            token,
            attachment,
        } => {
            let msg = match exec_admin_upload_schema(dc, &attachment).await {
                Ok(m) => m,
                Err(e) => tr!("Could not process the schema: {e}", "Gagal memproses schema: {e}"),
            };
            edit_original_or_warn(dc, &app_id, &token, &msg, &[], RESULT_PATIENCE).await;
        }
    }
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
            response: discord::msg_response(pick("Could not recognise the user.", "Tidak dapat mengenali pengguna."), &[], true),
            deferred: None,
        });
    };

    let Some(access) = check_access(settings, &user.person()).await? else {
        return Ok(InteractionOutcome {
            response: discord::msg_response(
                &tr!("Sorry, your Discord account is not allowed to use this bot yet.\n\nYour Discord User ID: `{}`\nAsk an admin to run:\n`/admin_allow user_id:{}`", "Maaf, akun Discord Anda belum diizinkan menggunakan bot ini.\n\nDiscord User ID Anda: `{}`\nMinta admin menjalankan:\n`/admin_allow user_id:{}`",
                    user.id, user.id
                ),
                &[],
                true,
            ),
            deferred: None,
        });
    };

    match interaction.kind {
        INTERACTION_APP_COMMAND => handle_slash_command(interaction, user, access).await,
        INTERACTION_MESSAGE_COMPONENT => handle_component(interaction, user).await,
        INTERACTION_MODAL_SUBMIT => handle_modal_submit(interaction, user).await,
        _ => Ok(InteractionOutcome {
            response: discord::msg_response(pick("This interaction type is not supported.", "Tipe interaksi tidak didukung."), &[], true),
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
            let (content, select, rows) = build_start_prompt(&user.id).await?;
            let response = match &select {
                Some(select) => discord::msg_response_select(&content, select, true),
                None => discord::msg_response(&content, &rows, true),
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
        "language" => {
            let (content, rows) = flow::language_prompt();
            Ok(InteractionOutcome {
                response: discord::msg_response(&content, &rows, true),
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
            let (draft, (photos, skipped)) = tokio::join!(
                get_active_session(&user.id),
                incoming_photos(&atts, caption)
            );
            let (content, rows) = save_attachments(
                draft?,
                &user.id,
                &photos,
                &skipped,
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
            let claim = match claim_for_create_doc(&user.id, None).await? {
                Ok(claim) => claim,
                Err(err_msg) => {
                    return Ok(InteractionOutcome {
                        response: discord::msg_response(&err_msg, &[], true),
                        deferred: None,
                    });
                }
            };
            Ok(InteractionOutcome {
                response: discord::deferred_response(false),
                deferred: Some(DeferredJob::CreateDoc {
                    app_id: interaction.application_id,
                    token: interaction.token,
                    channel_id: interaction.channel_id,
                    user,
                    claim,
                    from_button: false,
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
                    response: discord::msg_response(pick("Attach a template file.", "File template wajib dilampirkan."), &[], true),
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
                    response: discord::msg_response(pick("Attach a schema file.", "File schema wajib dilampirkan."), &[], true),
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
            response: discord::msg_response(pick("This command is for admins only.", "Perintah ini khusus admin."), &[], true),
            deferred: None,
        }),
        _ => Ok(InteractionOutcome {
            response: discord::msg_response(
                pick("Unknown command. Use `/start` or `/help`.", "Perintah tidak dikenal. Gunakan `/start` atau `/help`."),
                &[],
                true,
            ),
            deferred: None,
        }),
    }
}

/// Between [`START_SELECT_ID`] and the id of the user whose public menu it is.
const OWNER_MARK: char = '#';

/// Ties the buttons of a step that will stand in a public message.
async fn tie_if_public(user_key: &str, reply: StepReply, public: bool) -> Result<StepReply> {
    Ok(match reply {
        Ok((content, rows)) if public => Ok((
            content,
            flow::tie_to_draft(user_key, rows, MAX_CUSTOM_ID).await?,
        )),
        other => other,
    })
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
    // Whether a successful click replaces the message (see the module docs). A tied button or a
    // retry button only succeeds for the owner of its draft.
    let ephemeral = interaction.from_ephemeral_message();
    let owned = flow::tied_draft(custom_id).is_some()
        || custom_id.starts_with(flow::CREATE_DOC_RETRY_PREFIX);
    let replace = ephemeral || owned;

    if let Some(owner) = custom_id.strip_prefix(START_SELECT_ID)
        && (owner.is_empty() || owner.starts_with(OWNER_MARK))
    {
        let value = interaction
            .data
            .as_ref()
            .and_then(|d| d["values"][0].as_str())
            .unwrap_or("");
        // The menu is replaced by the first step, so it can't be picked again (a second pick
        // would silently cancel this draft). Anyone else gets their own ephemeral step.
        let own_menu = owner.strip_prefix(OWNER_MARK) == Some(user.id.as_str());
        let reply = start_session_for_choice(&user.id, value)
            .await?
            .ok_or_else(|| CHOICE_UNAVAILABLE.to_string());
        let reply = tie_if_public(&user.id, reply, own_menu && !ephemeral).await?;
        return Ok(step_reply(reply, ephemeral || own_menu));
    }

    let (action, tied) = match flow::tied_draft(custom_id) {
        Some((action, draft)) => (action, Some(draft)),
        None => (custom_id, None),
    };
    if let Some(field_key) = action.strip_prefix("open_field:") {
        let Some(session) = get_active_session(&user.id).await? else {
            return Ok(step_reply(
                Err(pick("There is no active draft yet. Use `/start`.", "Belum ada draft aktif. Gunakan `/start`.").into()),
                replace,
            ));
        };
        if tied.is_some_and(|draft| draft != session.id) {
            return Ok(step_reply(Err(flow::OLD_BUTTON.into()), replace));
        }
        if !is_current_field(&session, field_key) {
            return Ok(step_reply(Err(STEP_STALE.into()), replace));
        }
        let doc_type: DocTypeRow = db::table("doc_types")
            .find_or_fail(session.doc_type_id)
            .await?;
        let schema = DocSchema::from_json(&doc_type.schema_json).map_err(lerr)?;
        if let Some(field) = schema.find_field(field_key) {
            return Ok(InteractionOutcome {
                response: discord::modal_response(
                    &match tied {
                        Some(draft) => format!("modal_field:{field_key}#{draft}"),
                        None => format!("modal_field:{field_key}"),
                    },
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
    let claim = match flow::press_button(&user.id, custom_id).await? {
        Pressed::Reply(reply) => {
            let reply = tie_if_public(&user.id, reply, replace && !ephemeral).await?;
            return Ok(step_reply(reply, replace));
        }
        Pressed::CreateDoc(claim) => claim,
    };
    // Show `CREATE_DOC_PENDING` in place of the step, and generate in the background.
    let response = if replace {
        discord::update_message_response(&CREATE_DOC_PENDING, &[])
    } else {
        discord::msg_response(&CREATE_DOC_PENDING, &[], true)
    };
    Ok(InteractionOutcome {
        response,
        deferred: Some(DeferredJob::CreateDoc {
            app_id: interaction.application_id,
            token: interaction.token,
            channel_id: interaction.channel_id,
            user,
            claim,
            from_button: true,
        }),
    })
}

async fn handle_modal_submit(
    interaction: DiscordInteraction,
    user: DiscordUser,
) -> Result<InteractionOutcome> {
    // Only a modal opened from a button can update that button's message.
    let ephemeral = interaction.from_ephemeral_message();
    let data = interaction.data.unwrap_or(Value::Null);
    let custom_id = data["custom_id"].as_str().unwrap_or("");
    let (custom_id, tied) = match flow::tied_draft(custom_id) {
        Some((id, draft)) => (id, Some(draft)),
        None => (custom_id, None),
    };
    let replace = ephemeral || tied.is_some();
    let Some(field_key) = custom_id.strip_prefix("modal_field:") else {
        return Ok(step_reply(Err(pick("Unknown form.", "Form tidak dikenal.").into()), replace));
    };

    let value = data["components"]
        .as_array()
        .and_then(|rows| rows.first())
        .and_then(|row| row["components"].as_array())
        .and_then(|items| items.first())
        .and_then(|item| item["value"].as_str())
        .unwrap_or("")
        .trim();

    if let Some(draft) = tied {
        let session = get_active_session(&user.id).await?;
        if session.is_none_or(|session| session.id != draft) {
            return Ok(step_reply(Err(flow::OLD_BUTTON.into()), replace));
        }
    }
    let reply = submit_field_value(&user.id, Some(field_key), value).await?;
    let reply = tie_if_public(&user.id, reply, replace && !ephemeral).await?;
    Ok(step_reply(reply, replace))
}

/// Handle a regular DM/channel message delivered over Discord Gateway WebSocket.
/// Users can literally drag & drop screenshots directly into chat and reply plain text!
/// Takes the buttons off the user's previous public message and remembers `sent`, if any, as the
/// newest. Only one message at a time has buttons that way.
async fn retire_prompt(dc: &DiscordClient, user_id: &str, sent: Option<(&str, &Value)>) {
    let newest = sent.and_then(|(channel_id, message)| {
        Some((channel_id.to_string(), message["id"].as_str()?.to_string()))
    });
    if let Some((channel_id, message_id)) = dc.swap_newest_prompt(user_id, newest)
        && let Err(err) = dc.remove_buttons(&channel_id, &message_id).await
    {
        tracing::debug!(error = %err, "Old buttons stay visible");
    }
}

/// Answers a Gateway message with a step whose buttons belong to its author's draft.
async fn send_prompt(
    dc: &DiscordClient,
    msg: &DiscordMessage,
    content: &str,
    rows: ButtonRows,
) -> Result<()> {
    let user_id = &msg.author.id;
    let rows = flow::tie_to_draft(user_id, rows, MAX_CUSTOM_ID).await?;
    let sent = dc
        .send_channel_message(&msg.channel_id, content, &rows)
        .await?;
    // A notice without buttons leaves the step it is about usable.
    if !rows.is_empty() {
        retire_prompt(dc, user_id, Some((&msg.channel_id, &sent))).await;
    }
    Ok(())
}

pub async fn handle_gateway_message(
    dc: &DiscordClient,
    settings: &BotSettings,
    msg: DiscordMessage,
) -> Result<()> {
    if msg.author.bot {
        return Ok(());
    }

    let Some(access) = check_access(settings, &msg.author.person()).await? else {
        let trimmed = msg.content.trim();
        if trimmed.starts_with('!') {
            let _ = dc
                .send_channel_message(
                    &msg.channel_id,
                    &tr!("Sorry, your Discord account is not allowed yet.\nYour User ID: `{}`\nAsk an admin to run `/admin_allow user_id:{}`", "Maaf, akun Discord Anda belum diizinkan.\nUser ID Anda: `{}`\nMinta admin menjalankan `/admin_allow user_id:{}`",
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
                let (content, select, rows) = build_start_prompt(&msg.author.id).await?;
                match &select {
                    Some(select) => {
                        let own = SelectDef {
                            custom_id: format!("{START_SELECT_ID}{OWNER_MARK}{}", msg.author.id),
                            ..select.clone()
                        };
                        let sent = dc
                            .send_channel_select(&msg.channel_id, &content, &own)
                            .await?;
                        let sent = Some((msg.channel_id.as_str(), &sent));
                        retire_prompt(dc, &msg.author.id, sent).await;
                    }
                    None if rows.is_empty() => {
                        dc.send_channel_message(&msg.channel_id, &content, &[])
                            .await?;
                    }
                    None => send_prompt(dc, &msg, &content, rows).await?,
                }
                return Ok(());
            }
            "!status" => {
                let (content, rows) = build_status_prompt(&msg.author.id).await?;
                send_prompt(dc, &msg, &content, rows).await?;
                return Ok(());
            }
            "!language" => {
                // Not `send_prompt`: the draft's step keeps its buttons.
                let (content, rows) = flow::language_prompt();
                dc.send_channel_message(&msg.channel_id, &content, &rows)
                    .await?;
                return Ok(());
            }
            "!cancel" => {
                let (text, _) = reply_parts(cancel_active_session(&msg.author.id).await?);
                retire_prompt(dc, &msg.author.id, None).await;
                dc.send_channel_message(&msg.channel_id, &text, &[]).await?;
                return Ok(());
            }
            "!help" => {
                let text = build_help_text(access.is_admin());
                dc.send_channel_message(&msg.channel_id, &text, &[]).await?;
                return Ok(());
            }
            "!create_doc" | "!done" => {
                let claim = match claim_for_create_doc(&msg.author.id, None).await? {
                    Ok(claim) => claim,
                    Err(err) => {
                        dc.send_channel_message(&msg.channel_id, &err, &[]).await?;
                        return Ok(());
                    }
                };
                if let Err(err) = dc
                    .send_channel_message(
                        &msg.channel_id,
                        pick("Processing the photos & preparing the document, please wait...", "Sedang memproses foto & menyusun dokumen, mohon tunggu..."),
                        &[],
                    )
                    .await
                {
                    release_claim(&claim).await;
                    return Err(err);
                }
                retire_prompt(dc, &msg.author.id, None).await;
                let channel_id = &msg.channel_id;
                let sent = flow::create_doc(dc, &msg.author.person(), &claim, async |file| {
                    let size = file.bytes.len();
                    let message = FileMessage {
                        content: &file.caption,
                        filename: &file.filename,
                        mime_type: &file.mime_type,
                        bytes: file.bytes.into(),
                    };
                    let sent = dc.send_channel_file(channel_id, &message).await?;
                    Ok(sent.map(|sent| sent.into_stored(&file.filename, size)))
                })
                .await;
                let Err(failure) = sent else {
                    return Ok(());
                };
                let kept = if failure.retryable {
                    pick("\n\nYour photo draft is still saved.", "\n\nDraft foto Anda tetap tersimpan.")
                } else {
                    ""
                };
                dc.send_channel_message(
                    &msg.channel_id,
                    &tr!("Could not create the document:\n{}{kept}", "Gagal membuat dokumen:\n{}{kept}", failure.message),
                    &[],
                )
                .await?;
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
        let (draft, (photos, skipped)) = tokio::join!(
            get_active_session(&msg.author.id),
            incoming_photos(&msg.attachments, caption)
        );
        let draft = draft?;
        let draft_id = draft.as_ref().map(|draft| draft.id);
        let (content, mut rows) = save_attachments(
            draft,
            &msg.author.id,
            &photos,
            &skipped,
            Some(&msg.channel_id),
            Some(&msg.id),
        )
        .await?;
        if let Some(draft) = draft_id {
            rows = flow::tie_rows(draft, rows, MAX_CUSTOM_ID);
        }
        send_prompt(dc, &msg, &content, rows).await?;
        return Ok(());
    }

    // Handle plain text reply during Guided field collection
    if !trimmed.is_empty() {
        if let Some(session) = get_active_session(&msg.author.id).await? {
            if session.status == STATUS_COLLECTING_FIELDS {
                let (content, rows) =
                    reply_parts(submit_field_value(&msg.author.id, None, trimmed).await?);
                send_prompt(dc, &msg, &content, rows).await?;
            }
        }
    }

    Ok(())
}

/// The photos among `attachments`, all with the message's caption, and the files that are none.
async fn incoming_photos(
    attachments: &[DiscordAttachment],
    caption: Option<String>,
) -> (Vec<IncomingPhoto>, Vec<Skipped>) {
    let looks = attachments.iter().map(|a| async {
        let name = Some(a.filename.as_str());
        photo_file::check_label(a.content_type.as_deref(), name, a.size)?;
        // Discord measures every image it can read. Without a size, the file itself has to tell.
        if a.width.is_none() && !photo_file::url_is_image(&a.url).await {
            return Err(Skipped::not_an_image(name));
        }
        Ok(IncomingPhoto {
            url: a.url.clone(),
            id: Some(a.id.clone()),
            caption: caption.clone(),
        })
    });
    let (mut photos, mut skipped) = (Vec::new(), Vec::new());
    for look in futures_util::future::join_all(looks).await {
        match look {
            Ok(photo) => photos.push(photo),
            Err(file) => skipped.push(file),
        }
    }
    (photos, skipped)
}

/// Saves `photos` to the draft and names the files that were `skipped`.
async fn save_attachments(
    draft: Option<DocSessionRow>,
    user_id: &str,
    photos: &[IncomingPhoto],
    skipped: &[Skipped],
    channel_id: Option<&str>,
    message_id: Option<&str>,
) -> Result<(String, ButtonRows)> {
    let notice = photo_file::skipped_notice(skipped);
    if draft.is_some() && photos.is_empty() && !notice.is_empty() {
        return Ok((notice, Vec::new()));
    }
    let has_draft = draft.is_some();
    let (content, rows) =
        flow::save_photos(draft, user_id, photos, channel_id, message_id).await?;
    if has_draft && !notice.is_empty() {
        return Ok((format!("{content}\n\n{notice}"), rows));
    }
    Ok((content, rows))
}

fn build_help_text(is_admin: bool) -> String {
    let mut text = String::from(
        pick("**DocBot guide (Discord):**\n• `/start` (or `!start`) — Choose a document type & start a new draft\n• `/upload` — Upload 1–5 evidence photos at once (+ optional caption)\n• *Gateway/DM mode:* you can drag & drop photos into the chat!\n• `/status` — See the draft's progress & photo count\n• `/create_doc` — Process all photos & create the document (PDF/DOCX)\n• `/cancel` — Cancel the active draft\n• `/language` — Change the bot's language", "**Panduan DocBot (Discord):**\n\
        • `/start` (atau `!start`) — Pilih tipe dokumen & mulai draft baru\n\
        • `/upload` — Unggah 1–5 foto evidence sekaligus (+ caption opsional)\n\
        • *Mode Gateway/DM:* bisa langsung drag & drop foto ke chat!\n\
        • `/status` — Lihat progress draft & jumlah foto\n\
        • `/create_doc` — Proses semua foto & buat dokumen selesai (PDF/DOCX)\n\
        • `/cancel` — Batalkan draft aktif\n\
        • `/language` — Ganti bahasa bot"),
    );
    if is_admin {
        text.push_str(
            pick("\n\n**Admin commands:**\n• `/admin_users` — List whitelisted users\n• `/admin_allow` — Allow a Discord user\n• `/admin_revoke` — Revoke a user's access\n• `/admin_docs` — List document types\n• `/admin_upload_template` — Upload a `.typ` / `.docx` file\n• `/admin_upload_schema` — Upload a `.yaml` / `.json` file", "\n\n**Perintah Admin:**\n\
            • `/admin_users` — Daftar whitelist user\n\
            • `/admin_allow` — Izinkan user Discord\n\
            • `/admin_revoke` — Cabut akses user\n\
            • `/admin_docs` — Daftar tipe dokumen\n\
            • `/admin_upload_template` — Upload file `.typ` / `.docx`\n\
            • `/admin_upload_schema` — Upload file `.yaml` / `.json`"),
        );
    }
    text
}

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

async fn exec_create_doc_deferred(
    dc: &DiscordClient,
    target: &InteractionTarget<'_>,
    user: &DiscordUser,
    claim: &CreateDocClaim,
    from_button: bool,
) -> std::result::Result<(), CreateDocFailure> {
    let InteractionTarget {
        app_id,
        token,
        channel_id,
    } = *target;
    flow::create_doc(dc, &user.person(), claim, async |file| {
        let size = file.bytes.len();
        let message = FileMessage {
            content: &file.caption,
            filename: &file.filename,
            mime_type: &file.mime_type,
            bytes: file.bytes.into(),
        };
        // `@original` of a button is the message that was clicked, so the finished document goes
        // out as a new public message; `/create_doc`'s `@original` is already public.
        let sent = if from_button {
            dc.send_followup_with_file(app_id, token, channel_id, &message)
                .await?
        } else {
            dc.edit_interaction_with_file(app_id, token, channel_id, &message)
                .await?
        };
        Ok(sent.map(|sent| sent.into_stored(&file.filename, size)))
    })
    .await?;
    if from_button {
        edit_original_or_warn(dc, app_id, token, &CREATE_DOC_DONE, &[], RESULT_PATIENCE).await;
    }
    Ok(())
}

// ======================= ADMIN COMMANDS =======================

async fn admin_list_users_text() -> Result<String> {
    let users: Vec<WhitelistRow> = db::table("discord_users")
        .order_by(col("id").asc())
        .get()
        .await?;
    if users.is_empty() {
        return Ok(pick("The user whitelist is still empty.", "Whitelist user masih kosong.").into());
    }
    let mut lines = vec![pick("**Whitelisted users:**", "**Daftar User Whitelist:**").to_string()];
    for u in users {
        let status = if u.is_allowed { pick("active", "aktif") } else { pick("blocked", "diblokir") };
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
        return Ok(pick("The Discord User ID must be a number (snowflake).", "Discord User ID harus berupa angka (snowflake).").into());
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
    Ok(tr!("User `{id}` is allowed with role `{role}`.", "User `{id}` diizinkan dengan role `{role}`."))
}

async fn admin_revoke_user_exec(discord_id: &str) -> Result<String> {
    let id = discord_id.trim();
    let updated = db::table("discord_users")
        .filter(col("discord_user_id").eq(id))
        .update(values! { is_allowed: false, updated_at: laravel::now() })
        .await?;
    if updated > 0 {
        Ok(tr!("Access of user `{id}` was revoked.", "Akses user `{id}` dicabut."))
    } else {
        Ok(pick("That User ID is not in the whitelist.", "User ID tidak ditemukan di whitelist.").into())
    }
}

async fn admin_list_docs_text() -> Result<String> {
    let docs: Vec<DocTypeRow> = db::table("doc_types")
        .order_by(col("id").asc())
        .get()
        .await?;
    if docs.is_empty() {
        return Ok(pick("There are no document types yet.", "Belum ada tipe dokumen.").into());
    }
    let mut lines = vec![pick("**Registered document types:**", "**Tipe Dokumen Terdaftar:**").to_string()];
    for d in docs {
        let st = if d.is_active { pick("active", "aktif") } else { pick("inactive", "nonaktif") };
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
        return Ok(pick("The file must be `.typ` (PDF) or `.docx` (Word).", "Format file harus `.typ` (PDF) atau `.docx` (Word).").into());
    };

    let Some(doc_type): Option<DocTypeRow> = db::table("doc_types")
        .filter(col("slug").eq(slug.trim()))
        .first()
        .await?
    else {
        return Ok(tr!("Document type `{slug}` was not found.", "Tipe dokumen `{slug}` tidak ditemukan."));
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

    Ok(tr!("Template `{}` (v{version}, format `{tpl_format}`) is now active for document `{slug}`.", "Template `{}` (v{version}, format `{tpl_format}`) berhasil diaktifkan untuk dokumen `{slug}`.",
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
        pick("updated", "diperbarui")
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
        pick("created", "dibuat")
    };

    Ok(tr!("Document type `{}` ({}) was {action}! Make sure an active template is uploaded with `/admin_upload_template slug:{}`.", "Tipe dokumen `{}` ({}) berhasil {action}! Pastikan template aktif sudah diunggah via `/admin_upload_template slug:{}`.",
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
