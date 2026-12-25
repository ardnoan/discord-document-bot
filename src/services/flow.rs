//! Alur dokumen: whitelist, draft, isian, foto, dan Create Doc. Sama untuk semua platform.
//!
//! Modul ini tidak mengenal Discord maupun Telegram. Adaptor platform meneruskan pesan dan klik
//! user ke sini, lalu menampilkan teks (bertanda `**tebal**`, `*miring*`, dan kode dalam backtick)
//! beserta tombolnya dengan caranya sendiri.

use std::collections::BTreeMap;
use std::future::Future;

use laravel::Result;
use laravel::db::{self, Values, col, values};

use crate::config::services::BotSettings;
use crate::domain::lang::{self, Lang, Text, pick, tr};
use crate::domain::platform::Platform;
use crate::domain::schema::{DocSchema, InputMode, OutputFormat};
use crate::domain::session_machine::{
    self, STATUS_CANCELLED, STATUS_COLLECTING_FIELDS, STATUS_COLLECTING_PHOTOS, STATUS_COMPLETED,
    STATUS_GENERATING,
};
use crate::services::catalog::{self, StartOutcome};
use crate::services::doc_service::{
    DocSessionRow, DocTypeRow, GeneratedDocument, PhotoSource, SessionPhotoRow,
    generate_document_for_session, log_generation, log_generation_error, record_upload_timing,
};
use crate::services::stored_file::StoredFile;
use crate::services::typst_gen::CreatorInfo;
use crate::services::ui::{ButtonDef, ButtonRows, SelectDef};

/// `custom_id` of the `/start` select menu of document choices.
pub const START_SELECT_ID: &str = "pilih_dokumen";
pub const CHOICE_UNAVAILABLE: Text = Text {
    en: "This choice is no longer available. Run /start again.",
    id: "Pilihan ini sudah tidak aktif. Jalankan /start lagi.",
};
/// Shown in place of the Create Doc message while the document is generated.
pub const CREATE_DOC_PENDING: Text = Text {
    en: "Preparing your document…",
    id: "Sedang menyusun dokumen…",
};
/// What the Create Doc message says once the file was posted publicly below it.
pub const CREATE_DOC_DONE: Text = Text {
    en: "Document finished ✓ — the file is sent below.",
    id: "Dokumen selesai ✓ — file dikirim di bawah.",
};
/// Answer to a button of a draft that is not the user's current one.
pub const OLD_BUTTON: Text = Text {
    en: "This button does not belong to your current draft. Type /status to see it.",
    id: "Tombol ini bukan untuk draft Anda yang sekarang. Ketik /status untuk melihatnya.",
};
/// Answer to Create Doc while a job for the same draft still runs.
pub const CREATE_DOC_BUSY: Text = Text {
    en: "The document is being prepared.",
    id: "Dokumen sedang disusun.",
};
/// Answer to a "Coba lagi" button whose draft was cancelled, completed or replaced.
pub const DRAFT_INACTIVE: Text = Text {
    en: "This draft is no longer active. Run /start again.",
    id: "Draft ini sudah tidak aktif. Jalankan /start lagi.",
};
/// `custom_id` prefix of "Coba lagi": `create_doc:<session_id>` retries that one draft.
pub const CREATE_DOC_RETRY_PREFIX: &str = "create_doc:";
/// A draft `generating` for longer than this lost its job (the process died mid-generation),
/// so Create Doc may claim it again.
pub const STALE_CLAIM_MINUTES: i64 = 15;
/// Answer to a button or modal of a step the draft has already moved past.
pub const STEP_STALE: Text = Text {
    en: "This step has already passed. Continue from the latest message.",
    id: "Langkah ini sudah lewat. Lanjutkan dari pesan terbaru.",
};

/// Outcome of a step: `Ok` is the next prompt; `Err` is a notice sent on its own, leaving the
/// message and its buttons in place so the user can fix things and try again.
pub type StepReply = std::result::Result<(String, ButtonRows), String>;

/// The reply as plain text plus buttons, for paths that always send a new message.
pub fn reply_parts(reply: StepReply) -> (String, ButtonRows) {
    reply.unwrap_or_else(|notice| (notice, Vec::new()))
}

/// A user as seen by the core, whatever the platform.
#[derive(Debug, Clone)]
pub struct Person {
    /// See [`Platform::key`].
    pub key: String,
    pub username: String,
    /// Name to store in the whitelist until an admin sets one.
    pub full_name: String,
    /// Name for documents of someone who is not in the whitelist.
    pub display_name: String,
}

/// A photo the user sent, still on the platform's servers.
#[derive(Debug, Clone)]
pub struct IncomingPhoto {
    /// What the platform's [`PhotoSource`] needs to download it.
    pub url: String,
    pub id: Option<String>,
    pub caption: Option<String>,
}

/// A finished document on its way to the user.
pub struct OutgoingFile {
    pub caption: String,
    pub filename: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// What replaces the Create Doc message when generation fails. From a button the message has
/// lost its buttons, so it gets a "Coba lagi" button, but only when the draft is back to
/// collecting (`retryable`), so pressing it can succeed. It names the draft, so a later `/start`
/// can't make it build another one.
pub fn create_doc_failure_reply(
    err: &str,
    from_button: bool,
    retryable: bool,
    session_id: i64,
) -> (String, ButtonRows) {
    if !from_button || !retryable {
        return (tr!("Could not create the document: {err}", "Gagal membuat dokumen: {err}"), Vec::new());
    }
    (
        tr!("Could not create the document: {err}\n\nYour draft is still saved. Press **Try again**.", "Gagal membuat dokumen: {err}\n\nDraft Anda tetap tersimpan. Tekan **Coba lagi**."),
        vec![vec![ButtonDef::success(
            pick("Try again", "Coba lagi"),
            format!("{CREATE_DOC_RETRY_PREFIX}{session_id}"),
        )]],
    )
}

pub fn lerr(e: impl std::fmt::Display) -> laravel::Error {
    laravel::Error::msg(e.to_string())
}

#[derive(Debug, Clone, db::FromRow)]
pub struct WhitelistRow {
    pub id: i64,
    pub discord_user_id: String,
    pub username: Option<String>,
    pub full_name: Option<String>,
    pub role: String,
    pub is_allowed: bool,
    /// Chosen with `/language`; `None` = the bot's default.
    pub language: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AccessInfo {
    pub role: String,
}

impl AccessInfo {
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }
}

/// A draft moved to `generating` for one Create Doc job; no other job can claim it until it is
/// completed or released back to `resume_status`.
pub struct CreateDocClaim {
    pub session_id: i64,
    resume_status: String,
}

/// Why a finished document did not reach the user.
pub enum SendFailure {
    /// The platform takes no file of this size, so sending it again can't help.
    TooLarge(Platform),
    Other(laravel::Error),
}

impl From<laravel::Error> for SendFailure {
    fn from(err: laravel::Error) -> Self {
        Self::Other(err)
    }
}

/// Tells the user what to do about a document of `size` bytes that `platform` does not take.
fn too_large_message(platform: Platform, size: usize) -> String {
    let mb = size.div_ceil(1024 * 1024);
    match platform {
        // Servers with boosts allow more.
        Platform::Discord => tr!(
            "the document is {mb} MB, too large for Discord (usually at most 10 MB). Make it with fewer photos, or make it on Telegram (at most 50 MB).",
            "ukuran dokumennya {mb} MB, terlalu besar untuk Discord (biasanya paling besar 10 MB). Bagi jadi beberapa dokumen dengan foto lebih sedikit, atau buat lewat Telegram (paling besar 50 MB)."
        ),
        Platform::Telegram => tr!(
            "the document is {mb} MB, too large for Telegram (at most 50 MB). Make it with fewer photos.",
            "ukuran dokumennya {mb} MB, terlalu besar untuk Telegram (paling besar 50 MB). Bagi jadi beberapa dokumen dengan foto lebih sedikit."
        ),
    }
}

/// Why a Create Doc job failed, and whether the draft is collecting again so a retry can work.
pub struct CreateDocFailure {
    pub message: String,
    pub retryable: bool,
}

/// Whether `user` may use the bot. From here on, the running [`lang::scope`] is in their language.
pub async fn check_access(settings: &BotSettings, user: &Person) -> Result<Option<AccessInfo>> {
    let existing: Option<WhitelistRow> = db::table("discord_users")
        .filter(col("discord_user_id").eq(&user.key))
        .first()
        .await?;

    let bootstrap = settings.bootstrap_admin_discord_id.trim();
    let is_bootstrap_admin = !bootstrap.is_empty() && bootstrap == user.key;

    if let Some(row) = existing {
        if let Some(chosen) = row.language.as_deref().and_then(Lang::parse) {
            lang::set(chosen);
        }
        // Preserve any custom name configured by Admin in the whitelist!
        // Only fill `full_name` from the platform if it is empty or still the default placeholder.
        let keep_existing_name = row
            .full_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty() && *n != "Bootstrap Admin")
            .is_some();
        let full_name = if keep_existing_name {
            row.full_name.clone()
        } else {
            Some(user.full_name.clone())
        };
        // This runs for every message, so it only writes when there is something new.
        if row.username.as_ref() != Some(&user.username) || row.full_name != full_name {
            let _ = db::table("discord_users")
                .filter(col("id").eq(row.id))
                .update(values! {
                    username: user.username.clone(),
                    full_name: full_name,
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
                discord_user_id: user.key.clone(),
                username: user.username.clone(),
                full_name: user.full_name.clone(),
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

    // Anyone can find a Telegram bot, so there the whitelist always applies.
    if settings.open_access && Platform::of(&user.key) == Platform::Discord {
        return Ok(Some(AccessInfo {
            role: "user".into(),
        }));
    }

    Ok(None)
}

pub async fn get_active_session(user_key: &str) -> Result<Option<DocSessionRow>> {
    let statuses = [STATUS_COLLECTING_FIELDS, STATUS_COLLECTING_PHOTOS];
    let row = db::table("doc_sessions")
        .filter(col("discord_user_id").eq(user_key) & col("status").is_in(statuses))
        .order_by(col("id").desc())
        .first()
        .await?;
    Ok(row)
}

/// The user's active draft, and whether there is none because it is being made into a document
/// right now.
pub async fn current_drafts(user_key: &str) -> Result<(Option<DocSessionRow>, bool)> {
    let newest = async {
        db::table("doc_sessions")
            .filter(col("discord_user_id").eq(user_key))
            .order_by(col("id").desc())
            .first::<DocSessionRow>()
            .await
    };
    let (newest, active) = tokio::try_join!(newest, get_active_session(user_key))?;
    let Some(session) = newest.filter(|session| session.status == STATUS_GENERATING) else {
        return Ok((active, false));
    };
    release_stale_claim(&session).await?;
    let active = get_active_session(user_key).await?;
    let generating = active.is_none();
    Ok((active, generating))
}

/// `/start` text plus a select menu of every active (version, template) choice; no menu when
/// there is nothing to choose.
///
/// With a single choice and no open draft there is nothing to choose, so the draft starts right
/// away and its first step (text and buttons) is returned instead of a menu.
pub async fn build_start_prompt(
    user_key: &str,
) -> Result<(String, Option<SelectDef>, ButtonRows)> {
    let (choices, draft) = tokio::try_join!(catalog::list_choices(), get_active_session(user_key))?;
    if choices.is_empty() {
        let text = match Platform::of(user_key) {
            Platform::Discord => {
                pick("There is no active document type yet. Add one in the web admin or with `/admin_upload_schema`.", "Belum ada tipe dokumen aktif. Tambahkan melalui Web Admin atau `/admin_upload_schema`.")
            }
            Platform::Telegram => pick("There is no active document type yet. Contact an admin.", "Belum ada tipe dokumen aktif. Hubungi admin."),
        };
        return Ok((text.into(), None, Vec::new()));
    }
    if let ([only], None) = (choices.as_slice(), &draft) {
        if let Some((content, rows)) = start_session_for_choice(user_key, &only.id).await? {
            return Ok((content, None, rows));
        }
    }

    let select = SelectDef {
        custom_id: START_SELECT_ID.into(),
        placeholder: pick("Choose a document version and template", "Pilih versi dan template dokumen").into(),
        options: choices.into_iter().map(|c| (c.label, c.id)).collect(),
    };

    let mut text = String::from(
        pick("Welcome to **DocBot**!\nChoose the document (version and template) you want to create:", "Selamat datang di **DocBot**!\nPilih jenis dokumen (versi dan template) yang ingin dibuat:"),
    );
    if draft.is_some() {
        text.push_str(
            pick("\n\n*(You still have an active draft — see `/status` or `/create_doc`. Choosing a new type replaces the old draft.)*", "\n\n*(Anda masih memiliki draft aktif — cek `/status` atau `/create_doc`. Memilih tipe baru akan mengganti draft lama.)*"),
        );
    }
    Ok((text, Some(select), Vec::new()))
}

/// Old `start_doc:<slug>` button: start a draft on that version without pinning a template, so
/// generation uses the newest active one.
pub async fn start_session_for_slug(user_key: &str, slug: &str) -> Result<StepReply> {
    let unavailable = || Err(pick("The document type was not found or is inactive.", "Tipe dokumen tidak ditemukan atau nonaktif.").to_string());
    let doc_type_id: Option<i64> = db::table("doc_types")
        .filter(col("slug").eq(slug) & col("is_active").eq(true))
        .value("id")
        .await?;
    let Some(doc_type_id) = doc_type_id else {
        return Ok(unavailable());
    };
    match catalog::start_session(user_key, doc_type_id, None).await? {
        StartOutcome::Started {
            doc_type,
            schema,
            status,
            step_key,
            ..
        } => {
            let title = session_title(&doc_type, None).await?;
            Ok(Ok(render_step_prompt(
                Platform::of(user_key),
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
pub async fn start_session_for_choice(
    user_key: &str,
    choice: &str,
) -> Result<Option<(String, ButtonRows)>> {
    let Some((doc_type_id, template_id)) = catalog::parse_choice_id(choice) else {
        return Ok(None);
    };
    match catalog::start_session(user_key, doc_type_id, Some(template_id)).await? {
        StartOutcome::Started {
            session_id,
            doc_type,
            template_label,
            schema,
            status,
            step_key,
        } => {
            let label = template_label.unwrap_or_default();
            let title = catalog::choice_label(&doc_type.name, doc_type.version, &label);
            let (content, rows) = render_step_prompt(
                Platform::of(user_key),
                &title,
                &schema,
                status,
                step_key.as_deref(),
            );
            // Here, because the id is at hand: asking for it again takes the user another moment.
            let rows = tie_rows(
                session_id,
                rows,
                crate::services::telegram::MAX_CALLBACK_BYTES,
            );
            Ok(Some((content, rows)))
        }
        StartOutcome::Unavailable => Ok(None),
    }
}

/// `<name> v<version> · <template label>` for the template a session renders with (the pinned
/// one, else the newest active one); `<name> v<version>` when there is none.
pub async fn session_title(doc_type: &DocTypeRow, template_id: Option<i64>) -> Result<String> {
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
/// How to answer depends on the `platform`: Telegram has no forms, so fields are typed there.
pub fn render_step_prompt(
    platform: Platform,
    title: &str,
    schema: &DocSchema,
    status: &str,
    step_key: Option<&str>,
) -> (String, ButtonRows) {
    if status == STATUS_COLLECTING_FIELDS {
        if let Some(key) = step_key {
            if let Some(field) = schema.find_field(key) {
                let req_tag = if field.required {
                    pick(" (required)", " (wajib)")
                } else {
                    pick(" (optional)", " (opsional)")
                };
                let mut msg = tr!("**[{}]**\nEnter: **{}**{}", "**[{}]**\nMasukkan data: **{}**{}",
                    title, field.label, req_tag
                );
                if let Some(ph) = &field.placeholder {
                    if !ph.trim().is_empty() {
                        msg.push_str(&format!("\n{ph}"));
                    }
                }
                if session_machine::rest_is_optional(schema, key) {
                    msg.push_str(pick("\nYou can also send the photos right away.", "\nBoleh juga langsung kirim fotonya."));
                }
                let mut row1 = Vec::new();
                match platform {
                    Platform::Discord => {
                        msg.push_str(pick("\n\n*Click the button below to fill it in with a form, or type it in the chat (if Gateway mode is on).*", "\n\n*Klik tombol di bawah untuk mengisi lewat form modal, atau ketik langsung di chat (jika mode Gateway aktif).*"));
                        row1.push(ButtonDef::primary(
                            tr!("Fill in: {}", "Isi: {}", field.label),
                            format!("open_field:{}", field.key),
                        ));
                    }
                    Platform::Telegram => {
                        msg.push_str(pick("\n\n*Type your answer in this chat.*", "\n\n*Ketik jawabannya di chat ini.*"));
                    }
                }
                if !field.required {
                    row1.push(ButtonDef::secondary(
                        pick("Skip", "Lewati (Skip)"),
                        format!("skip_field:{}", field.key),
                    ));
                }
                let row2 = vec![ButtonDef::danger(pick("Cancel draft", "Batalkan Draft"), "cancel_doc")];
                return (msg, vec![row1, row2]);
            }
        }
    }

    if let Some(sec_key) = step_key {
        if let Some(sec) = schema.find_section(sec_key) {
            let min_info = if sec.min_photos > 0 {
                tr!("at least {} photo(s)", "minimal {} foto", sec.min_photos)
            } else {
                pick("optional", "opsional").into()
            };
            let mut msg = tr!("**[{}]**\nUpload photos for this section:\n• **{}** ({})", "**[{}]**\nSilakan unggah foto untuk bagian:\n• **{}** ({})",
                title, sec.label, min_info
            );
            if let Some(desc) = &sec.description {
                if !desc.trim().is_empty() {
                    msg.push_str(&format!("\n{desc}"));
                }
            }
            msg.push_str(match platform {
                Platform::Discord => {
                    pick("\n\nUse `/upload` (1–5 photos at once), or drag & drop photos into the DM/channel if Gateway mode is on.", "\n\nGunakan `/upload` (bisa 1–5 foto sekaligus), atau langsung drag & drop foto ke DM/channel jika mode Gateway aktif.")
                }
                Platform::Telegram => {
                    pick("\n\nSend the photos in this chat, several at once is fine. Send them as a **File** if the text in them must stay sharp.", "\n\nKirim fotonya di chat ini, boleh beberapa sekaligus. Kirim sebagai **File** kalau tulisannya harus tetap tajam.")
                }
            });

            let prev_exists = session_machine::prev_photo_section(schema, Some(sec_key)).is_some();
            let next_exists = session_machine::next_photo_section(schema, Some(sec_key)).is_some();
            let mut rows = Vec::new();
            let mut nav_row = Vec::new();
            if prev_exists {
                nav_row.push(ButtonDef::secondary(pick("Previous section", "Bagian Sebelumnya"), "prev_section"));
            }
            if next_exists {
                nav_row.push(ButtonDef::primary(
                    pick("Next section", "Lanjut Bagian Berikutnya"),
                    "next_section",
                ));
            }
            if !nav_row.is_empty() {
                rows.push(nav_row);
            }
            rows.push(vec![
                ButtonDef::success(pick("Create Doc now", "Create Doc Sekarang"), "create_doc"),
                ButtonDef::danger(pick("Cancel", "Batalkan"), "cancel_doc"),
            ]);
            return (msg, rows);
        }
    }

    let how = match platform {
        Platform::Discord => {
            pick("Upload your photos with `/upload` (or drag & drop them in Gateway mode).", "Silakan unggah foto-foto Anda dengan `/upload` (atau langsung drag & drop di mode Gateway).")
        }
        Platform::Telegram => {
            pick("Send your photos in this chat, several at once is fine. Send them as a **File** if the text in them must stay sharp.", "Kirim foto-foto Anda di chat ini, boleh beberapa sekaligus. Kirim sebagai **File** kalau tulisannya harus tetap tajam.")
        }
    };
    let msg = tr!("**[{title}]**\n{how}\nWhen you are done, click **Create Doc** or type `/create_doc`.", "**[{title}]**\n{how}\nSetelah selesai, klik **Create Doc** atau ketik `/create_doc`."
    );
    (
        msg,
        vec![vec![
            ButtonDef::success("Create Doc", "create_doc"),
            ButtonDef::danger(pick("Cancel", "Batalkan"), "cancel_doc"),
        ]],
    )
}

pub async fn submit_field_value(
    user_key: &str,
    expected_key: Option<&str>,
    value: &str,
) -> Result<StepReply> {
    let Some(session) = get_active_session(user_key).await? else {
        return Ok(Err(pick("There is no active draft yet. Use `/start`.", "Belum ada draft aktif. Gunakan `/start`.").into()));
    };
    let doc_type: DocTypeRow = db::table("doc_types")
        .find_or_fail(session.doc_type_id)
        .await?;
    let schema = DocSchema::from_json(&doc_type.schema_json).map_err(lerr)?;

    // A modal names its field; it only counts while that field is still the current step.
    if let Some(key) = expected_key {
        if !is_current_field(&session, key) {
            return Ok(Err(STEP_STALE.into()));
        }
    }
    let Some(current_key) = session
        .current_step_key
        .clone()
        .filter(|_| session.status == STATUS_COLLECTING_FIELDS)
    else {
        return Ok(Err(pick("There is no active field.", "Tidak ada field aktif.").into()));
    };
    let required = schema.find_field(&current_key).is_some_and(|f| f.required);
    if required && value.trim().is_empty() {
        return Ok(Err(pick("This field is required.", "Field ini wajib diisi.").into()));
    }

    let mut fields: BTreeMap<String, String> =
        serde_json::from_str(&session.fields_data).unwrap_or_default();
    if !value.trim().is_empty() {
        fields.insert(current_key.clone(), value.trim().to_string());
    }
    let fields_json = serde_json::to_string(&fields).map_err(lerr)?;

    let (next_status, next_step) = session_machine::advance_after_field(&schema, &current_key);
    let save = async {
        db::table("doc_sessions")
            .filter(col("id").eq(session.id))
            .update(values! {
                fields_data: fields_json,
                status: next_status,
                current_step_key: next_step.clone(),
                updated_at: laravel::now(),
            })
            .await
    };
    let count = async {
        db::table("session_photos")
            .filter(col("session_id").eq(session.id))
            .count()
            .await
    };
    let (_, photos) = tokio::try_join!(save, count)?;
    // The photos came first and this was the last question: only Create Doc is left.
    if photos > 0 && next_status == STATUS_COLLECTING_PHOTOS && next_step.is_none() {
        return Ok(Ok((
            tr!("Saved. The draft has **{photos}** photo(s). Send more or click **Create Doc**.", "Tersimpan. Draft berisi **{photos}** foto. Kirim lagi atau klik **Create Doc**."),
            vec![vec![
                ButtonDef::success("Create Doc", "create_doc"),
                ButtonDef::danger(pick("Cancel", "Batalkan"), "cancel_doc"),
            ]],
        )));
    }

    let title = session_title(&doc_type, session.template_id).await?;
    Ok(Ok(render_step_prompt(
        Platform::of(user_key),
        &title,
        &schema,
        next_status,
        next_step.as_deref(),
    )))
}

/// Whether `field_key` is the field the draft is waiting for, so its button or modal still applies.
pub fn is_current_field(session: &DocSessionRow, field_key: &str) -> bool {
    session.status == STATUS_COLLECTING_FIELDS
        && session.current_step_key.as_deref() == Some(field_key)
}

/// `expected_key` is the field named on the skip button; `None` for buttons sent before it was.
pub async fn skip_current_field(user_key: &str, expected_key: Option<&str>) -> Result<StepReply> {
    let Some(session) = get_active_session(user_key).await? else {
        return Ok(Err(pick("There is no active draft yet.", "Belum ada draft aktif.").into()));
    };
    let current = expected_key.or(session.current_step_key.as_deref());
    if !current.is_some_and(|key| is_current_field(&session, key)) {
        return Ok(Err(STEP_STALE.into()));
    }
    let doc_type: DocTypeRow = db::table("doc_types")
        .find_or_fail(session.doc_type_id)
        .await?;
    let schema = DocSchema::from_json(&doc_type.schema_json).map_err(lerr)?;
    let Some(current_key) = session.current_step_key.clone() else {
        return Ok(Err(pick("There is no active field.", "Tidak ada field aktif.").into()));
    };

    if schema
        .find_field(&current_key)
        .map(|f| f.required)
        .unwrap_or(false)
    {
        return Ok(Err(pick("This field is required and can't be skipped.", "Field ini wajib diisi dan tidak bisa dilewati.").into()));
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
        Platform::of(user_key),
        &title,
        &schema,
        next_status,
        next_step.as_deref(),
    )))
}

pub async fn move_to_section(user_key: &str, forward: bool) -> Result<StepReply> {
    let Some(session) = get_active_session(user_key).await? else {
        return Ok(Err(pick("There is no active draft yet.", "Belum ada draft aktif.").into()));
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
            Platform::of(user_key),
            &title,
            &schema,
            STATUS_COLLECTING_PHOTOS,
            Some(&sec_key),
        )))
    } else {
        Ok(Err(
            pick("There is no other section in that direction. Press **Create Doc** on the step message to create the document.", "Tidak ada bagian lain di arah tersebut. Tekan **Create Doc** pada pesan langkah untuk membuat dokumen.")
                .into(),
        ))
    }
}

/// Adds `photos` to the user's active draft, `session`.
pub async fn save_photos(
    session: Option<DocSessionRow>,
    user_key: &str,
    photos: &[IncomingPhoto],
    channel_id: Option<&str>,
    message_id: Option<&str>,
) -> Result<(String, ButtonRows)> {
    let Some(session) = session else {
        return Ok((
            pick("There is no active document draft yet. Use `/start` before sending photos.", "Belum ada draft dokumen aktif. Gunakan `/start` terlebih dahulu sebelum mengirim foto.")
                .into(),
            Vec::new(),
        ));
    };

    if photos.is_empty() {
        return Ok((
            pick("No valid image file (PNG/JPG/WEBP) was found.", "Tidak ada file gambar valid (PNG/JPG/WEBP) yang terdeteksi.").into(),
            Vec::new(),
        ));
    }

    let doc_type = async {
        db::table("doc_types")
            .find_or_fail::<DocTypeRow>(session.doc_type_id)
            .await
    };
    let count = async {
        db::table("session_photos")
            .filter(col("session_id").eq(session.id))
            .count()
            .await
    };
    let (doc_type, total_existing) = tokio::try_join!(doc_type, count)?;
    let schema = DocSchema::from_json(&doc_type.schema_json).map_err(lerr)?;
    let total_existing = total_existing as usize;

    let remaining = schema
        .image_rules
        .max_photos_per_doc
        .saturating_sub(total_existing);
    if remaining == 0 {
        return Ok((
            tr!("The photo limit is reached ({} photos). Use `/create_doc` to finish.", "Batas maksimum foto tercapai ({} foto). Gunakan `/create_doc` untuk menyelesaikan.",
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
    let now = laravel::now();
    // One statement, so all or none: after an error the user sends them again, and must not get
    // some twice.
    let rows: Vec<Values> = photos
        .iter()
        .take(remaining)
        .enumerate()
        .map(|(idx, photo)| {
            values! {
                session_id: session.id,
                section_key: section_key.clone(),
                attachment_url: photo.url.clone(),
                attachment_id: photo.id.clone(),
                channel_id: channel_id.map(|s| s.to_string()),
                message_id: message_id.map(|s| s.to_string()),
                caption: photo.caption.clone(),
                sort_order: (total_existing + idx + 1) as i32,
                created_at: now.clone(),
                updated_at: now.clone(),
            }
        })
        .collect();
    db::table("session_photos").insert(rows).await?;
    let saved = photos.len().min(remaining);
    tracing::info!(
        session_id = session.id,
        user_key,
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
        nav_row.push(ButtonDef::secondary(pick("Previous section", "Bagian Sebelumnya"), "prev_section"));
    }
    if next_exists {
        nav_row.push(ButtonDef::primary(
            pick("Next section", "Lanjut Bagian Berikutnya"),
            "next_section",
        ));
    }
    if !nav_row.is_empty() {
        rows.push(nav_row);
    }
    rows.push(vec![
        ButtonDef::success("Create Doc", "create_doc"),
        ButtonDef::danger(pick("Cancel", "Batalkan"), "cancel_doc"),
    ]);

    let sec_label = section_key
        .as_deref()
        .and_then(|k| schema.find_section(k))
        .map(|s| format!(" **[{}]**", s.label))
        .unwrap_or_default();

    let left_out = photos.len() - saved;
    let next = if left_out > 0 {
        tr!("{left_out} more photo(s) were **not saved** because the limit is {} photos. Click **Create Doc**.", "{left_out} foto lain **tidak disimpan** karena batasnya {} foto. Klik **Create Doc**.",
            schema.image_rules.max_photos_per_doc
        )
    } else {
        pick("Send more or click **Create Doc**.", "Kirim lagi atau klik **Create Doc**.").into()
    };
    // Still waiting for an optional field: it can be typed now as well.
    let open_field = session
        .current_step_key
        .as_deref()
        .filter(|key| {
            session.status == STATUS_COLLECTING_FIELDS
                && session_machine::rest_is_optional(&schema, key)
        })
        .and_then(|key| schema.find_field(key));
    let next = match open_field {
        Some(field) => tr!("{next}\nOptional, type it in the chat: **{}**.", "{next}\nOpsional, ketik di chat: **{}**.", field.label),
        None => next,
    };
    Ok((
        tr!("{saved} photo(s) saved{sec_label} (draft total: **{total_now}**). {next}", "{saved} foto tersimpan{sec_label} (total draft: **{total_now}** foto). {next}"),
        rows,
    ))
}

pub async fn build_status_prompt(user_key: &str) -> Result<(String, ButtonRows)> {
    let Some(session) = get_active_session(user_key).await? else {
        return Ok((
            pick("There is no active draft right now. Use `/start` to begin.", "Tidak ada draft aktif saat ini. Gunakan `/start` untuk mulai.").into(),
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
    let mut msg = tr!("**Draft status:** {} ({})\nMode: `{}`\n", "**Status Draft:** {} ({})\nMode: `{}`\n",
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
    msg.push_str(&tr!("\n**Total photos:** {}\n", "\n**Total Foto:** {}\n", photos.len()));
    for s in &schema.photo_sections {
        let c = photos
            .iter()
            .filter(|p| p.section_key.as_deref() == Some(s.key.as_str()))
            .count();
        msg.push_str(&tr!("• {}: {} photo(s) (min {})\n", "• {}: {} foto (min {})\n",
            s.label, c, s.min_photos
        ));
    }

    Ok((
        msg,
        vec![vec![
            ButtonDef::success("Create Doc", "create_doc"),
            ButtonDef::danger(pick("Cancel", "Batalkan"), "cancel_doc"),
        ]],
    ))
}

/// `Ok` (no buttons) when a draft was cancelled, `Err` when there was none.
pub async fn cancel_active_session(user_key: &str) -> Result<StepReply> {
    let statuses = [STATUS_COLLECTING_FIELDS, STATUS_COLLECTING_PHOTOS];
    let updated = db::table("doc_sessions")
        .filter(col("discord_user_id").eq(user_key) & col("status").is_in(statuses))
        .update(values! {
            status: STATUS_CANCELLED,
            updated_at: laravel::now(),
        })
        .await?;
    Ok(if updated > 0 {
        Ok((
            pick("The active draft was cancelled. Use `/start` to begin a new one.", "Draft aktif telah dibatalkan. Gunakan `/start` untuk mulai baru.").into(),
            Vec::new(),
        ))
    } else {
        Err(pick("There is no active draft to cancel.", "Tidak ada draft aktif yang perlu dibatalkan.").into())
    })
}

pub async fn validate_ready_for_create_doc(session: &DocSessionRow) -> Result<Option<String>> {
    let doc_type = async {
        db::table("doc_types")
            .find_or_fail::<DocTypeRow>(session.doc_type_id)
            .await
    };
    let photos = async {
        db::table("session_photos")
            .filter(col("session_id").eq(session.id))
            .get::<SessionPhotoRow>()
            .await
    };
    let (doc_type, photos) = tokio::try_join!(doc_type, photos)?;
    let schema = DocSchema::from_json(&doc_type.schema_json).map_err(lerr)?;
    let input_mode = InputMode::from_str_loose(&doc_type.input_mode);
    let fields: BTreeMap<String, String> =
        serde_json::from_str(&session.fields_data).unwrap_or_default();

    let missing_fields = session_machine::missing_required_fields(input_mode, &schema, &fields);
    if !missing_fields.is_empty() {
        let labels: Vec<&str> = missing_fields.iter().map(|f| f.label.as_str()).collect();
        return Ok(Some(tr!("Some required data is still missing: **{}**\nPlease complete it first.", "Masih ada data wajib yang belum diisi: **{}**\nSilakan lengkapi terlebih dahulu.",
            labels.join(", ")
        )));
    }

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for p in &photos {
        if let Some(k) = &p.section_key {
            *counts.entry(k.clone()).or_default() += 1;
        }
    }
    let photo_errs =
        session_machine::missing_required_photos(input_mode, &schema, &counts, photos.len());
    if !photo_errs.is_empty() {
        return Ok(Some(tr!("The document can't be created yet:\n{}", "Belum bisa membuat dokumen:\n{}",
            photo_errs.join("\n")
        )));
    }
    Ok(None)
}

pub async fn resolve_creator_info(user: &Person) -> CreatorInfo {
    let row: Option<WhitelistRow> = db::table("discord_users")
        .filter(col("discord_user_id").eq(&user.key))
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
        let display_name = whitelist_name.unwrap_or_else(|| user.display_name.clone());
        let username = r
            .username
            .filter(|u| !u.trim().is_empty())
            .unwrap_or_else(|| user.username.clone());
        CreatorInfo {
            discord_id: Platform::id_of(&user.key).into(),
            display_name,
            username,
            role: r.role,
        }
    } else {
        CreatorInfo {
            discord_id: Platform::id_of(&user.key).into(),
            display_name: user.display_name.clone(),
            username: user.username.clone(),
            role: "user".into(),
        }
    }
}

pub fn doc_caption(doc: &GeneratedDocument, doc_name: &str) -> String {
    tr!("**{}** is ready! ({} photo(s) • {} • {} KB)\n`{}`", "**{}** selesai! ({} foto • {} • {} KB)\n`{}`",
        doc_name,
        doc.photo_count,
        doc.filename,
        doc.metrics.output_kb,
        doc.metrics.short_summary()
    )
}

/// Validate the user's draft and move it to `generating` in one conditional UPDATE, so of two
/// fast Create Doc clicks only one starts a job. `target` is the draft of a "Coba lagi" button;
/// `None` is the user's active draft. `Err` is the notice for the user.
pub async fn claim_for_create_doc(
    user_key: &str,
    target: Option<i64>,
) -> Result<std::result::Result<CreateDocClaim, String>> {
    let mut latest = db::table("doc_sessions").filter(col("discord_user_id").eq(user_key));
    if let Some(id) = target {
        latest = latest.filter(col("id").eq(id));
    }
    let latest = async {
        latest
            .order_by(col("id").desc())
            .first::<DocSessionRow>()
            .await
    };
    let claimable = async || match target {
        None => get_active_session(user_key).await,
        Some(id) => {
            let collecting = [STATUS_COLLECTING_FIELDS, STATUS_COLLECTING_PHOTOS];
            db::table("doc_sessions")
                .filter(
                    col("id").eq(id)
                        & col("discord_user_id").eq(user_key)
                        & col("status").is_in(collecting),
                )
                .first()
                .await
        }
    };
    let (latest, mut session) = tokio::try_join!(latest, claimable())?;
    if let Some(stuck) = latest.as_ref().filter(|s| s.status == STATUS_GENERATING) {
        release_stale_claim(stuck).await?;
        session = claimable().await?;
    }
    let Some(session) = session else {
        // A job for this draft still runs (or a click just took over a stale one).
        if latest.is_some_and(|s| s.status == STATUS_GENERATING) {
            return Ok(Err(CREATE_DOC_BUSY.into()));
        }
        if target.is_some() {
            return Ok(Err(DRAFT_INACTIVE.into()));
        }
        return Ok(Err(
            pick("There is no active draft yet. Use `/start` first.", "Belum ada draft aktif. Gunakan `/start` terlebih dahulu.").into(),
        ));
    };
    if let Some(err_msg) = validate_ready_for_create_doc(&session).await? {
        return Ok(Err(err_msg));
    }
    // Only from the state just validated: a click that lost the race finds it changed.
    let claimed = db::table("doc_sessions")
        .filter(col("id").eq(session.id) & col("status").eq(session.status.as_str()))
        .update(values! {
            status: STATUS_GENERATING,
            updated_at: laravel::now(),
        })
        .await?;
    if claimed == 0 {
        return Ok(Err(CREATE_DOC_BUSY.into()));
    }
    Ok(Ok(CreateDocClaim {
        session_id: session.id,
        resume_status: session.status,
    }))
}

/// The collecting status `session` goes back to when its claim is dropped.
pub async fn resume_status(session: &DocSessionRow) -> Result<&'static str> {
    let schema_json: Option<String> = db::table("doc_types")
        .filter(col("id").eq(session.doc_type_id))
        .value("schema_json")
        .await?;
    let schema = schema_json.and_then(|json| DocSchema::from_json(&json).ok());
    Ok(session_machine::collecting_status_for_step(
        schema.as_ref(),
        session.current_step_key.as_deref(),
    ))
}

/// Put a `generating` draft whose claim is older than `STALE_CLAIM_MINUTES` back to collecting,
/// so it can be claimed again. Claims, releases and completions all set `updated_at`, so a job
/// that is still running is never taken over.
pub async fn release_stale_claim(session: &DocSessionRow) -> Result<()> {
    use laravel::time::{Dates, ToSpan};
    let cutoff = laravel::now().minus(STALE_CLAIM_MINUTES.minutes());
    let status = resume_status(session).await?;
    let released = db::table("doc_sessions")
        .filter(
            col("id").eq(session.id)
                & col("status").eq(STATUS_GENERATING)
                & col("updated_at").lt(cutoff),
        )
        .update(values! {
            status: status,
            updated_at: laravel::now(),
        })
        .await?;
    if released > 0 {
        tracing::warn!(session_id = session.id, "Released a stale create_doc claim");
    }
    Ok(())
}

/// `custom_id` prefix of the `/language` buttons: `lang:<code>`.
const LANGUAGE_PREFIX: &str = "lang:";

/// `/language`: the current language and a button for each. In both languages, for someone who
/// can't read the current one.
pub fn language_prompt() -> (String, ButtonRows) {
    let buttons = [Lang::En, Lang::Id].map(|lang| {
        let id = format!("{LANGUAGE_PREFIX}{}", lang.code());
        if lang == lang::current() {
            ButtonDef::primary(lang.name(), id)
        } else {
            ButtonDef::secondary(lang.name(), id)
        }
    });
    let text = format!(
        "**Language / Bahasa:** {}\nChoose the bot's language. / Pilih bahasa bot.",
        lang::current().name()
    );
    (text, vec![buttons.into()])
}

/// The language of a `/language` button.
pub fn language_choice(custom_id: &str) -> Option<Lang> {
    Lang::parse(custom_id.strip_prefix(LANGUAGE_PREFIX)?)
}

/// Remembers the language of `user_key` and answers in it.
pub async fn choose_language(user_key: &str, chosen: Lang) -> Result<String> {
    let saved = db::table("discord_users")
        .filter(col("discord_user_id").eq(user_key))
        .update(values! { language: chosen.code(), updated_at: laravel::now() })
        .await?;
    if saved == 0 {
        // With BOT_OPEN_ACCESS people can use the bot without a row to keep the choice in.
        return Ok(pick(
            "Your language can only be saved after an admin adds you to the whitelist.",
            "Bahasa Anda baru bisa disimpan setelah admin menambahkan Anda ke whitelist.",
        )
        .into());
    }
    lang::set(chosen);
    Ok(pick(
        "The bot now speaks **English** to you. Change it any time with `/language`.",
        "Bot sekarang memakai **Bahasa Indonesia** untuk Anda. Ganti kapan saja dengan `/language`.",
    )
    .into())
}

/// What a pressed button leads to.
pub enum Pressed {
    Reply(StepReply),
    /// Create Doc: the draft is claimed, and the adapter generates it with [`create_doc`].
    CreateDoc(CreateDocClaim),
}

/// Adds the current draft's id to the buttons that act on "the" draft (`cancel_doc#42`), at most
/// `max_len` bytes each. For messages that stay in a chat: a button of an earlier draft must not
/// touch the current one, nor may someone else's button.
pub async fn tie_to_draft(user_key: &str, rows: ButtonRows, max_len: usize) -> Result<ButtonRows> {
    if !rows.iter().flatten().any(|b| needs_draft(&b.custom_id)) {
        return Ok(rows);
    }
    Ok(match get_active_session(user_key).await? {
        Some(session) => tie_rows(session.id, rows, max_len),
        None => rows,
    })
}

/// Whether a button acts on "the" draft without naming it.
fn needs_draft(id: &str) -> bool {
    let plain = ["create_doc", "cancel_doc", "next_section", "prev_section"].contains(&id);
    let field = id.starts_with("skip_field") || id.starts_with("open_field:");
    plain || (field && tied_draft(id).is_none())
}

/// [`tie_to_draft`] for a draft whose id is known. Leaves buttons that are already tied.
pub fn tie_rows(draft: i64, mut rows: ButtonRows, max_len: usize) -> ButtonRows {
    for button in rows.iter_mut().flatten() {
        let id = button.custom_id.as_str();
        if !needs_draft(id) {
            continue;
        }
        let skips = id.starts_with("skip_field");
        let mut tied = format!("{id}#{draft}");
        if skips && tied.len() > max_len {
            tied = format!("skip_field#{draft}");
        }
        if tied.len() <= max_len {
            button.custom_id = tied;
        }
    }
    rows
}

/// The action and draft of an id made by [`tie_to_draft`]; `None` for other ids.
pub fn tied_draft(custom_id: &str) -> Option<(&str, i64)> {
    let (action, draft) = custom_id.rsplit_once('#')?;
    Some((action, draft.parse().ok()?))
}

/// Handles a button by its `custom_id`, tied to a draft or not. Buttons that need something from
/// the platform, such as Discord's forms, are handled by the adapter before this.
pub async fn press_button(user_key: &str, custom_id: &str) -> Result<Pressed> {
    let Some((action, draft)) = tied_draft(custom_id) else {
        return press_plain_button(user_key, custom_id).await;
    };
    if action == "create_doc" {
        // Knows by itself what to say about a draft that is busy or gone.
        return press_create_doc(user_key, Some(draft)).await;
    }
    let current = get_active_session(user_key).await?;
    if current.is_none_or(|session| session.id != draft) {
        return Ok(Pressed::Reply(Err(OLD_BUTTON.into())));
    }
    press_plain_button(user_key, action).await
}

async fn press_plain_button(user_key: &str, custom_id: &str) -> Result<Pressed> {
    if let Some(chosen) = language_choice(custom_id) {
        let text = choose_language(user_key, chosen).await?;
        return Ok(Pressed::Reply(Ok((text, Vec::new()))));
    }
    if catalog::parse_choice_id(custom_id).is_some() {
        let step = start_session_for_choice(user_key, custom_id).await?;
        return Ok(Pressed::Reply(
            step.ok_or_else(|| CHOICE_UNAVAILABLE.into()),
        ));
    }
    if let Some(slug) = custom_id.strip_prefix("start_doc:") {
        return Ok(Pressed::Reply(
            start_session_for_slug(user_key, slug).await?,
        ));
    }
    if let Some(field_key) = custom_id.strip_prefix("skip_field:") {
        return Ok(Pressed::Reply(
            skip_current_field(user_key, Some(field_key)).await?,
        ));
    }
    if let Some(id) = custom_id.strip_prefix(CREATE_DOC_RETRY_PREFIX) {
        // An id that can't be parsed matches no draft, so it gets the same notice.
        return press_create_doc(user_key, Some(id.parse().unwrap_or(0))).await;
    }
    let reply = match custom_id {
        // Buttons sent before the skip button named its field, or without room for the name.
        "skip_field" => skip_current_field(user_key, None).await?,
        "prev_section" => move_to_section(user_key, false).await?,
        "next_section" => move_to_section(user_key, true).await?,
        "cancel_doc" => cancel_active_session(user_key).await?,
        "create_doc" => return press_create_doc(user_key, None).await,
        _ => Err(pick("Unknown button.", "Tombol tidak dikenal.").into()),
    };
    Ok(Pressed::Reply(reply))
}

async fn press_create_doc(user_key: &str, target: Option<i64>) -> Result<Pressed> {
    Ok(match claim_for_create_doc(user_key, target).await? {
        Ok(claim) => Pressed::CreateDoc(claim),
        Err(notice) => Pressed::Reply(Err(notice)),
    })
}

/// Put a claimed draft back to collecting. `false` when it is no longer `generating` (gone,
/// cancelled, completed) or the update failed, i.e. a retry could not pick it up.
pub async fn release_claim(claim: &CreateDocClaim) -> bool {
    let released = db::table("doc_sessions")
        .filter(col("id").eq(claim.session_id) & col("status").eq(STATUS_GENERATING))
        .update(values! {
            status: claim.resume_status.clone(),
            updated_at: laravel::now(),
        })
        .await;
    match released {
        Ok(rows) => rows > 0,
        Err(err) => {
            tracing::warn!(error = %err, session_id = claim.session_id, "Releasing create_doc draft failed");
            false
        }
    }
}

pub async fn release_claim_failure(claim: &CreateDocClaim, message: String) -> CreateDocFailure {
    let retryable = release_claim(claim).await;
    CreateDocFailure { message, retryable }
}

/// Mark the draft completed, once its file has reached the user.
pub async fn complete_claim(claim: &CreateDocClaim) {
    let completed = db::table("doc_sessions")
        .filter(col("id").eq(claim.session_id) & col("status").eq(STATUS_GENERATING))
        .update(values! {
            status: STATUS_COMPLETED,
            updated_at: laravel::now(),
        })
        .await;
    if let Err(err) = completed {
        tracing::warn!(error = %err, session_id = claim.session_id, "Marking draft completed failed");
    }
}

/// Generate the claimed draft's document; on failure the draft is released for a retry.
pub async fn generate_claimed(
    source: &impl PhotoSource,
    user: &Person,
    claim: &CreateDocClaim,
) -> std::result::Result<(GeneratedDocument, String), CreateDocFailure> {
    match try_generate_claimed(source, user, claim).await {
        Ok(generated) => Ok(generated),
        Err(err) => Err(release_claim_failure(claim, err.to_string()).await),
    }
}

pub async fn try_generate_claimed(
    source: &impl PhotoSource,
    user: &Person,
    claim: &CreateDocClaim,
) -> Result<(GeneratedDocument, String)> {
    let session = async {
        db::table("doc_sessions")
            .filter(col("id").eq(claim.session_id) & col("status").eq(STATUS_GENERATING))
            .first::<DocSessionRow>()
            .await
    };
    let (session, creator) = tokio::join!(session, resolve_creator_info(user));
    let session = session?.ok_or_else(|| laravel::Error::msg(pick("The active draft was not found.", "Draft aktif tidak ditemukan.")))?;
    let doc_type: DocTypeRow = db::table("doc_types")
        .find_or_fail(session.doc_type_id)
        .await?;
    let schema = DocSchema::from_json(&doc_type.schema_json).map_err(lerr)?;

    match generate_document_for_session(source, &session, &doc_type, &schema, &creator).await {
        Ok(doc) => Ok((doc, doc_type.name)),
        Err(err) => {
            log_generation_error(
                session.id,
                &user.key,
                &doc_type.slug,
                &doc_type.output_format,
                &format!("{err}"),
            )
            .await;
            Err(err)
        }
    }
}

/// Generate the claimed draft's document and hand it to `send`, which delivers it and says where it
/// is (`None` when the platform did not tell). The draft is marked completed only after that; any
/// failure before releases it, so "Coba lagi" (or another Create Doc) can start again.
pub async fn create_doc<S, F>(
    source: &impl PhotoSource,
    person: &Person,
    claim: &CreateDocClaim,
    send: S,
) -> std::result::Result<(), CreateDocFailure>
where
    S: FnOnce(OutgoingFile) -> F,
    F: Future<Output = std::result::Result<Option<StoredFile>, SendFailure>>,
{
    let (doc, doc_name) = generate_claimed(source, person, claim).await?;
    let file = OutgoingFile {
        caption: doc_caption(&doc, &doc_name),
        filename: doc.filename.clone(),
        mime_type: doc.mime_type.clone(),
        bytes: doc.bytes,
    };
    let size = file.bytes.len();
    let upload = async {
        let t_send = std::time::Instant::now();
        let sent = send(file).await;
        (sent, t_send.elapsed().as_millis() as i64)
    };
    let (log_id, (sent, upload_ms)) = tokio::join!(log_generation(&doc.log, &doc.metrics), upload);
    let too_large = matches!(sent, Err(SendFailure::TooLarge(_)));
    let outcome = sent.map_err(|failure| match failure {
        SendFailure::TooLarge(platform) => too_large_message(platform, size),
        SendFailure::Other(err) => err.to_string(),
    });
    let error = outcome.as_ref().err().cloned();
    let complete = async {
        if error.is_none() {
            complete_claim(claim).await;
        }
    };
    tokio::join!(
        complete,
        record_upload_timing(log_id, doc.metrics, upload_ms, &doc.filename, outcome),
    );
    match error {
        Some(message) => {
            let mut failure = release_claim_failure(claim, message).await;
            if too_large && failure.retryable {
                failure.retryable = false;
                failure.message.push_str(pick(
                    "\n\nYour draft is still saved. Cancel it with `/cancel` to start again.",
                    "\n\nDraft Anda tetap tersimpan. Batalkan dengan `/cancel` untuk mulai lagi.",
                ));
            }
            Err(failure)
        }
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_doc_failure_from_button_offers_retry() {
        let (content, rows) = create_doc_failure_reply("Typst error", true, true, 42);
        assert!(
            content.contains("Gagal membuat dokumen: Typst error"),
            "{content}"
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].len(), 1);
        assert_eq!(rows[0][0].label, "Coba lagi");
        // It retries that draft, not whatever draft is active when it is pressed.
        assert_eq!(rows[0][0].custom_id, "create_doc:42");
        assert_eq!(rows[0][0].style, crate::services::ui::ButtonStyle::Success);

        // `/create_doc` made a new message; no button there, as before.
        let (content, rows) = create_doc_failure_reply("Typst error", false, true, 42);
        assert_eq!(content, "Gagal membuat dokumen: Typst error");
        assert!(rows.is_empty());
    }

    #[test]
    fn create_doc_failure_without_draft_offers_no_retry() {
        // The draft is gone (or could not be put back), so "Coba lagi" could never succeed.
        let (content, rows) =
            create_doc_failure_reply("Draft aktif tidak ditemukan.", true, false, 42);
        assert!(
            content.contains("Draft aktif tidak ditemukan."),
            "{content}"
        );
        assert!(!content.contains("Coba lagi"), "{content}");
        assert!(!content.contains("tetap tersimpan"), "{content}");
        assert!(rows.is_empty());
    }

    /// Busy slots and a render that takes too long both end like any other failure: the draft is
    /// collecting again and the message offers "Coba lagi".
    #[laravel::test(app = crate::testing::create)]
    async fn render_timeouts_release_the_draft_for_a_retry(
        _app: laravel::Application,
    ) -> Result<()> {
        use crate::services::render_limit::{self, RenderTimeouts};
        use std::time::Duration;
        let _serial = render_limit::SLOT_TESTS.lock().await;
        crate::services::seeder::ensure_seeded().await?;
        let doc_type_id: Option<i64> = db::table("doc_types")
            .filter(col("slug").eq("d2p"))
            .value("id")
            .await?;
        let user = Person {
            key: "809545341077946398".into(),
            username: "ardnoan".into(),
            full_name: "ardnoan".into(),
            display_name: "@ardnoan".into(),
        };
        let now = laravel::now();
        let session_id: i64 = db::table("doc_sessions")
            .insert_get_id(
                values! {
                    discord_user_id: user.key.clone(),
                    doc_type_id: doc_type_id.expect("seeded d2p"),
                    status: STATUS_GENERATING,
                    current_step_key: Option::<String>::None,
                    fields_data: "{}",
                    created_at: now.clone(),
                    updated_at: now,
                },
                "id",
            )
            .await?;
        let claim = CreateDocClaim {
            session_id,
            resume_status: STATUS_COLLECTING_PHOTOS.into(),
        };
        struct NoPhotos;
        impl PhotoSource for NoPhotos {
            async fn fetch(&self, _photo: &SessionPhotoRow) -> Result<Vec<u8>> {
                unreachable!("the draft has no photos")
            }
        }
        let source = NoPhotos;
        let long = Duration::from_secs(60);

        for (busy, timeouts, expected) in [
            (
                true,
                RenderTimeouts {
                    slot: Duration::from_millis(50),
                    render: long,
                },
                render_limit::SLOT_TIMEOUT_MESSAGE,
            ),
            (
                false,
                RenderTimeouts {
                    slot: long,
                    render: Duration::from_millis(100),
                },
                render_limit::RENDER_TIMEOUT_MESSAGE,
            ),
        ] {
            let slots: Vec<_> =
                std::iter::from_fn(|| busy.then(render_limit::try_acquire)?).collect();
            // A real render can finish within milliseconds in release builds, so slow it down.
            let result = render_limit::RENDER_DELAY
                .scope(
                    Duration::from_secs(1),
                    render_limit::with_timeouts_for_tests(
                        timeouts,
                        generate_claimed(&source, &user, &claim),
                    ),
                )
                .await;
            drop(slots);
            let failure = result.err().expect("the render must time out");
            assert_eq!(failure.message, expected);
            assert!(failure.retryable, "{expected}");
            let status: Option<String> = db::table("doc_sessions")
                .filter(col("id").eq(session_id))
                .value("status")
                .await?;
            assert_eq!(status.as_deref(), Some(STATUS_COLLECTING_PHOTOS));
            let (content, rows) =
                create_doc_failure_reply(&failure.message, true, failure.retryable, session_id);
            assert!(
                content.contains(&*expected) && content.contains("Coba lagi"),
                "{content}"
            );
            assert_eq!(rows[0][0].custom_id, format!("create_doc:{session_id}"));

            db::table("doc_sessions")
                .filter(col("id").eq(session_id))
                .update(values! { status: STATUS_GENERATING })
                .await?;
        }
        render_limit::wait_until_idle().await;

        // The same draft renders once there is time and a slot.
        let (doc, _) = generate_claimed(&source, &user, &claim)
            .await
            .map_err(|f| lerr(f.message))?;
        assert!(doc.bytes.starts_with(b"%PDF"));
        Ok(())
    }
}
