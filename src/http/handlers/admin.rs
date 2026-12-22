use std::collections::{BTreeMap, HashMap};

use laravel::config::Section;
use laravel::container::Inject;
use laravel::db::{self, col, values};
use laravel::http::{Download, UploadedFile, header};
use laravel::prelude::*;
use laravel::rate_limit::{self, Limit};
use laravel::time::ToSpan;
use laravel::view::View;
use serde::Serialize;
use subtle::ConstantTimeEq;

use crate::config::services::{BotSettings, WEAK_ADMIN_PASSWORD_MESSAGE, admin_password_is_weak};
use crate::domain::lang::{Text, pick, tr};
use crate::domain::clock::wib_timestamp;
use crate::domain::platform::Platform;
use crate::domain::schema::{
    DEFAULT_FILENAME_TEMPLATE, DocSchema, FilenameVars, InputMode, MAX_FILENAME_CHARS,
    OutputFormat, PortableDocConfig, SchemaError, validate_key,
};
use crate::services::bot_handler::save_new_template;
use crate::services::catalog::label_from_filename;
use crate::services::discord::{DiscordClient, SentFile};
use crate::services::doc_service::{DocTemplateRow, DocTypeRow, GenerationMetrics, PhotoTiming};
use crate::services::docx_gen::build_starter_docx;
use crate::services::preview::{
    DEFAULT_PREVIEW_PHOTOS, MAX_PREVIEW_PHOTOS, MAX_PREVIEW_TEXT_BYTES, PreviewError,
    PreviewRequest, PreviewTemplate, render_preview,
};
use crate::services::seeder::{STARTER_D2P_SCHEMA_YAML, STARTER_D2P_TYPST};
use crate::services::telegram::{SentDocument, TelegramClient};

/// Label of the starter template created together with a new document type.
const STARTER_LABEL: &str = "Standar";

/// Longest template label, in characters (matches `maxlength` in the forms).
const MAX_LABEL_CHARS: usize = 100;

/// Longest user ID accepted; Discord and Telegram IDs have at most 19 digits today.
const MAX_USER_ID_DIGITS: usize = 20;

/// Longest filename pattern, in characters (matches `maxlength` in the form).
const MAX_FILENAME_PATTERN_CHARS: usize = 200;

/// Warning after a template change leaves an active version without a usable template.
const NO_ACTIVE_TEMPLATE_WARNING: Text = Text {
    en: "This version no longer appears in /start because it has no active template.",
    id: "Versi ini tidak lagi muncul di /start karena tidak punya template aktif.",
};

#[derive(Debug, Clone, db::FromRow, Serialize)]
pub struct AdminDocTypeView {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub description: Option<String>,
    pub output_format: String,
    pub input_mode: String,
    pub schema_json: String,
    pub is_active: bool,
    pub family: Option<String>,
    pub version: i32,
}

const DOC_TYPE_VIEW_COLUMNS: [&str; 10] = [
    "id",
    "slug",
    "name",
    "description",
    "output_format",
    "input_mode",
    "schema_json",
    "is_active",
    "family",
    "version",
];

/// One version row of the grouped document type list.
#[derive(Debug, Clone, Serialize)]
pub struct AdminVersionView {
    #[serde(flatten)]
    pub doc: AdminDocTypeView,
    pub active_templates: usize,
}

/// All versions of one family, oldest version first.
#[derive(Debug, Clone, Serialize)]
pub struct AdminFamilyView {
    pub family: String,
    pub versions: Vec<AdminVersionView>,
}

#[derive(Debug, Clone, db::FromRow, Serialize)]
pub struct AdminTemplateMetaView {
    pub id: i64,
    pub doc_type_id: i64,
    pub version: i32,
    pub filename: String,
    pub format: String,
    pub is_active: bool,
    pub label: Option<String>,
}

const TEMPLATE_META_COLUMNS: [&str; 7] = [
    "id",
    "doc_type_id",
    "version",
    "filename",
    "format",
    "is_active",
    "label",
];

/// A filename placeholder shown under the filename pattern form.
#[derive(Debug, Clone, Serialize)]
pub struct FilenamePlaceholderView {
    pub name: String,
    pub description: String,
}

/// A log whose document can't be looked up: unknown, never located, or an unreadable location.
const FILE_NOT_RECORDED: Text = Text {
    en: "This document's location was not recorded.",
    id: "Lokasi dokumen ini tidak tercatat.",
};

#[derive(Debug, Clone, db::FromRow)]
struct LogFileRow {
    filename: Option<String>,
    file_platform: Option<String>,
    file_ref: Option<String>,
}

#[derive(Debug, Clone, db::FromRow)]
struct ActiveTemplateRow {
    doc_type_id: i64,
    format: String,
}

#[derive(Debug, Clone, db::FromRow)]
struct TemplateDownloadRow {
    filename: String,
    format: String,
    doc_type_id: i64,
    content_bytes: Vec<u8>,
}

#[derive(Debug, Clone, db::FromRow, Serialize)]
pub struct AdminUserView {
    pub id: i64,
    pub discord_user_id: String,
    pub username: Option<String>,
    pub full_name: Option<String>,
    pub role: String,
    pub is_allowed: bool,
}

#[derive(Debug, Clone, db::FromRow, Serialize)]
pub struct AdminLogView {
    pub id: i64,
    pub discord_user_id: String,
    pub doc_type_slug: String,
    pub output_format: String,
    pub photo_count: i32,
    pub duration_ms: i64,
    pub status: String,
    pub error_message: Option<String>,
    pub metrics_json: Option<String>,
    pub file_ref: Option<String>,
}

#[laravel::input]
pub struct LoginInput {
    pub password: String,
}

#[laravel::input]
pub struct CreateDocTypeInput {
    pub slug: String,
    pub name: String,
    pub description: Option<String>,
    pub output_format: String,
    pub input_mode: String,
    pub schema_text: Option<String>,
}

#[laravel::input]
pub struct UpdateDocTypeInput {
    pub name: String,
    pub description: Option<String>,
    pub output_format: String,
    pub input_mode: String,
    pub schema_text: String,
}

#[laravel::input]
#[validate(anyone)]
pub struct UploadTemplateInput {
    pub template_file: UploadedFile,
    pub sync_format: Option<String>,
    pub label: Option<String>,
}

#[laravel::input]
pub struct SaveTypstSourceInput {
    pub filename: Option<String>,
    pub typst_source: String,
    pub template_id: Option<String>,
    pub label: Option<String>,
}

/// Preview form: everything optional so a bad request still gets a JSON error, not a redirect.
#[laravel::input]
pub struct PreviewFormInput {
    pub template_id: Option<String>,
    pub schema_text: Option<String>,
    pub template_source: Option<String>,
    pub photos: Option<String>,
}

#[laravel::input]
pub struct TemplateLabelInput {
    pub label: Option<String>,
}

#[laravel::input]
pub struct FilenamePatternInput {
    pub filename_template: Option<String>,
}

#[laravel::query]
pub struct DocTypeEditQuery {
    /// Template to load in the inline Typst editor.
    pub template: Option<i64>,
}

/// A whitelist row as shown: the platform by name and its ID without our prefix.
#[derive(Debug, Clone, Serialize)]
pub struct AdminUserDisplay {
    #[serde(flatten)]
    pub user: AdminUserView,
    pub platform: &'static str,
    pub platform_id: String,
}

impl From<AdminUserView> for AdminUserDisplay {
    fn from(user: AdminUserView) -> Self {
        Self {
            platform: Platform::of(&user.discord_user_id).label(),
            platform_id: Platform::id_of(&user.discord_user_id).into(),
            user,
        }
    }
}

#[laravel::input]
pub struct AddUserInput {
    /// Missing in forms opened before Telegram support: Discord.
    pub platform: Option<String>,
    pub user_id: String,
    pub full_name: Option<String>,
    pub role: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AdminLogMetricsView {
    pub db_load_ms: i64,
    pub download_ms: i64,
    pub process_ms: i64,
    pub render_ms: i64,
    pub upload_ms: i64,
    pub total_ms: i64,
    pub raw_total_kb: i64,
    pub processed_total_kb: i64,
    pub output_kb: i64,
    pub bottleneck: String,
    pub pct_download: u32,
    pub pct_process: u32,
    pub pct_render: u32,
    pub pct_upload: u32,
    pub photos: Vec<PhotoTiming>,
}

impl From<GenerationMetrics> for AdminLogMetricsView {
    fn from(m: GenerationMetrics) -> Self {
        let sum = (m.download_ms + m.process_ms + m.render_ms + m.upload_ms).max(1);
        let pct = |v: i64| ((v.max(0) * 100) / sum) as u32;
        Self {
            db_load_ms: m.db_load_ms,
            download_ms: m.download_ms,
            process_ms: m.process_ms,
            render_ms: m.render_ms,
            upload_ms: m.upload_ms,
            total_ms: m.total_ms,
            raw_total_kb: m.raw_total_kb,
            processed_total_kb: m.processed_total_kb,
            output_kb: m.output_kb,
            bottleneck: m.bottleneck,
            pct_download: pct(m.download_ms),
            pct_process: pct(m.process_ms),
            pct_render: pct(m.render_ms),
            pct_upload: pct(m.upload_ms),
            photos: m.photos,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AdminLogDisplay {
    pub id: i64,
    pub platform: &'static str,
    pub platform_id: String,
    pub creator_name: Option<String>,
    pub creator_username: Option<String>,
    pub doc_type_slug: String,
    pub output_format: String,
    pub photo_count: i32,
    pub duration_ms: i64,
    pub status: String,
    pub error_message: Option<String>,
    pub metrics: Option<AdminLogMetricsView>,
    /// Whether the sent document's location is known, so it can be downloaded again.
    pub has_file: bool,
}

async fn enrich_logs(rows: Vec<AdminLogView>) -> laravel::Result<Vec<AdminLogDisplay>> {
    let users: Vec<AdminUserView> = db::table("discord_users")
        .select([
            "id",
            "discord_user_id",
            "username",
            "full_name",
            "role",
            "is_allowed",
        ])
        .get()
        .await?;
    let user_map: HashMap<String, (Option<String>, Option<String>)> = users
        .into_iter()
        .map(|u| (u.discord_user_id, (u.full_name, u.username)))
        .collect();

    Ok(rows
        .into_iter()
        .map(|r| {
            let (creator_name, creator_username) = user_map
                .get(&r.discord_user_id)
                .cloned()
                .unwrap_or((None, None));
            let metrics = r
                .metrics_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<GenerationMetrics>(s).ok())
                .map(AdminLogMetricsView::from);
            AdminLogDisplay {
                id: r.id,
                platform: Platform::of(&r.discord_user_id).label(),
                platform_id: Platform::id_of(&r.discord_user_id).into(),
                creator_name,
                creator_username,
                doc_type_slug: r.doc_type_slug,
                output_format: r.output_format,
                photo_count: r.photo_count,
                duration_ms: r.duration_ms,
                status: r.status,
                error_message: r.error_message,
                metrics,
                has_file: r.file_ref.is_some(),
            }
        })
        .collect())
}

#[laravel::input]
pub struct UpdateRoleInput {
    pub role: String,
}

#[laravel::input]
pub struct UpdateNameInput {
    pub full_name: String,
}

// ==================== AUTH ====================

pub async fn login_form(settings: Section<BotSettings>, session: Session) -> View {
    let locked = admin_password_is_weak(&settings.admin_password);
    let error: Option<String> = if locked {
        Some(WEAK_ADMIN_PASSWORD_MESSAGE.to_string())
    } else {
        session.get("flash_error")
    };
    view("admin.login", data! { error, locked })
}

pub async fn login_submit(
    settings: Section<BotSettings>,
    session: Session,
    request: Request,
) -> laravel::Result<Redirect> {
    // A weak or empty ADMIN_PASSWORD locks the panel: reject before comparing anything.
    if admin_password_is_weak(&settings.admin_password) {
        session.flash("flash_error", WEAK_ADMIN_PASSWORD_MESSAGE);
        return Ok(Redirect::to("/admin/login"));
    }
    // Count the attempt atomically before comparing anything, so a concurrent burst can't slip
    // past the limit; over it, refuse without checking the password.
    let ip = request.ip();
    let limiter_key = format!("admin-login:{ip}");
    if let Err(too_many) = rate_limit::attempt(&limiter_key, login_limit()).await? {
        tracing::warn!(ip = %ip, "Login admin diblokir sementara (terlalu banyak percobaan)");
        let wait = too_many.retry_after();
        let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
        let minutes = seconds.div_ceil(60).max(1);
        session.flash(
            "flash_error",
            tr!(
                "Too many login attempts. Try again in {minutes} minute(s).",
                "Terlalu banyak percobaan login. Coba lagi dalam {minutes} menit."
            ),
        );
        return Ok(Redirect::to("/admin/login"));
    }
    let form = request.parse::<LoginInput>()?;
    let expected = settings.admin_password.trim().as_bytes();
    let provided = form.password.trim().as_bytes();
    if expected.len() == provided.len() && expected.ct_eq(provided).unwrap_u8() == 1 {
        rate_limit::clear(&limiter_key).await?;
        session.put("admin_authed", true);
        session.regenerate()?;
        return Ok(Redirect::to("/admin"));
    }
    tracing::warn!(ip = %ip, "Login admin gagal");
    session.flash("flash_error", pick("Wrong admin password.", "Password admin salah."));
    Ok(Redirect::to("/admin/login"))
}

/// Admin login attempts allowed per client IP: 5 every 15 minutes, cleared on success.
fn login_limit() -> Limit {
    Limit::per(5, 15.minutes())
}

pub async fn logout(session: Session) -> laravel::Result<Redirect> {
    session.invalidate()?;
    Ok(Redirect::to("/admin/login"))
}

// ==================== DASHBOARD ====================

pub async fn dashboard(session: Session) -> laravel::Result<View> {
    let doc_count = db::table("doc_types").count().await?;
    let active_docs = db::table("doc_types")
        .filter(col("is_active").eq(true))
        .count()
        .await?;
    let user_count = db::table("discord_users").count().await?;
    let all_logs: Vec<AdminLogView> = db::table("generation_logs")
        .select([
            "id",
            "discord_user_id",
            "doc_type_slug",
            "output_format",
            "photo_count",
            "duration_ms",
            "status",
            "error_message",
            "metrics_json",
            "file_ref",
        ])
        .order_by(col("id").desc())
        .limit(100)
        .get()
        .await?;

    let total_generated = db::table("generation_logs").count().await?;
    let success_count = all_logs.iter().filter(|l| l.status == "success").count();
    let error_count = all_logs.iter().filter(|l| l.status != "success").count();
    let total_photos: i64 = all_logs.iter().map(|l| l.photo_count as i64).sum();
    let success_rate = if all_logs.is_empty() {
        0
    } else {
        (success_count * 100) / all_logs.len()
    };
    let success_dur_sum: i64 = all_logs
        .iter()
        .filter(|l| l.status == "success")
        .map(|l| l.duration_ms)
        .sum();
    let avg_duration_ms = if success_count > 0 {
        success_dur_sum / (success_count as i64)
    } else {
        0
    };

    // Average stage breakdown across logs that have detailed metrics
    let parsed_metrics: Vec<GenerationMetrics> = all_logs
        .iter()
        .filter_map(|l| l.metrics_json.as_deref())
        .filter_map(|s| serde_json::from_str::<GenerationMetrics>(s).ok())
        .collect();
    let m_count = parsed_metrics.len() as i64;
    let avg_download_ms = if m_count > 0 {
        parsed_metrics.iter().map(|m| m.download_ms).sum::<i64>() / m_count
    } else {
        0
    };
    let avg_process_ms = if m_count > 0 {
        parsed_metrics.iter().map(|m| m.process_ms).sum::<i64>() / m_count
    } else {
        0
    };
    let avg_render_ms = if m_count > 0 {
        parsed_metrics.iter().map(|m| m.render_ms).sum::<i64>() / m_count
    } else {
        0
    };
    let avg_upload_ms = if m_count > 0 {
        parsed_metrics.iter().map(|m| m.upload_ms).sum::<i64>() / m_count
    } else {
        0
    };
    let has_metrics = m_count > 0;
    let stage_sum = (avg_download_ms + avg_process_ms + avg_render_ms + avg_upload_ms).max(1);
    let pct_avg_download = ((avg_download_ms * 100) / stage_sum) as u32;
    let pct_avg_process = ((avg_process_ms * 100) / stage_sum) as u32;
    let pct_avg_render = ((avg_render_ms * 100) / stage_sum) as u32;
    let pct_avg_upload = ((avg_upload_ms * 100) / stage_sum) as u32;

    let recent_rows: Vec<AdminLogView> = all_logs.into_iter().take(8).collect();
    let recent_logs = enrich_logs(recent_rows).await?;

    let flash_ok: Option<String> = session.get("flash_ok");
    let flash_error: Option<String> = session.get("flash_error");

    Ok(view(
        "admin.dashboard",
        data! {
            active_nav => "dashboard",
            doc_count,
            active_docs,
            user_count,
            total_generated,
            success_count,
            error_count,
            success_rate,
            total_photos,
            avg_duration_ms,
            has_metrics,
            avg_download_ms,
            avg_process_ms,
            avg_render_ms,
            avg_upload_ms,
            pct_avg_download,
            pct_avg_process,
            pct_avg_render,
            pct_avg_upload,
            recent_logs,
            flash_ok,
            flash_error,
        },
    ))
}

// ==================== DOC TYPES ====================

pub async fn doc_types_index(session: Session) -> laravel::Result<View> {
    let docs: Vec<AdminDocTypeView> = db::table("doc_types")
        .select(DOC_TYPE_VIEW_COLUMNS)
        .order_by(col("id").asc())
        .get()
        .await?;
    let active_templates: Vec<ActiveTemplateRow> = db::table("doc_templates")
        .select(["doc_type_id", "format"])
        .filter(col("is_active").eq(true))
        .get()
        .await?;
    let families = group_by_family(docs, &active_templates);
    let doc_count = families.iter().map(|f| f.versions.len()).sum::<usize>();
    let flash_ok: Option<String> = session.get("flash_ok");
    let flash_error: Option<String> = session.get("flash_error");
    Ok(view(
        "admin.doc_types",
        data! {
            active_nav => "doc_types",
            families,
            doc_count,
            flash_ok,
            flash_error,
        },
    ))
}

/// Group versions by family (a row without one is its own family, named by its slug), families
/// by name and versions by number. A version counts only its active templates of the format its
/// output needs (pdf → typst, docx → docx), the ones `/start` offers.
fn group_by_family(
    docs: Vec<AdminDocTypeView>,
    active_templates: &[ActiveTemplateRow],
) -> Vec<AdminFamilyView> {
    let mut families: BTreeMap<String, Vec<AdminVersionView>> = BTreeMap::new();
    for doc in docs {
        let family = doc.family.clone().unwrap_or_else(|| doc.slug.clone());
        let tpl_format = OutputFormat::from_str_loose(&doc.output_format).template_format();
        let count = active_templates
            .iter()
            .filter(|t| t.doc_type_id == doc.id && t.format == tpl_format)
            .count();
        families.entry(family).or_default().push(AdminVersionView {
            doc,
            active_templates: count,
        });
    }
    families
        .into_iter()
        .map(|(family, mut versions)| {
            versions.sort_by_key(|v| (v.doc.version, v.doc.id));
            AdminFamilyView { family, versions }
        })
        .collect()
}

/// Copy version `id` as the next version of its family: slug `<family>-v<n>`, inactive, with
/// every active template and its label. A unique clash (slug taken, or a parallel click took the
/// number) is a flash error, never a server error.
pub async fn doc_types_new_version(
    Params(id): Params<i64>,
    session: Session,
) -> laravel::Result<Redirect> {
    let source: DocTypeRow = db::table("doc_types").find_or_fail(id).await?;
    let family = source.family.clone().unwrap_or_else(|| source.slug.clone());

    let created = db::transaction(async |_tx| {
        let max: Option<i32> = db::table("doc_types")
            .filter(col("family").eq(&family))
            .max("version")
            .await?;
        let version = max.unwrap_or(0).max(source.version) + 1;
        let slug = format!("{family}-v{version}");
        let now = laravel::now();
        let new_id: i64 = db::table("doc_types")
            .insert_get_id(
                values! {
                    slug: slug.clone(),
                    name: source.name.clone(),
                    description: source.description.clone(),
                    output_format: source.output_format.clone(),
                    input_mode: source.input_mode.clone(),
                    schema_json: source.schema_json.clone(),
                    is_active: false,
                    family: family.clone(),
                    version: version,
                    created_at: now.clone(),
                    updated_at: now.clone(),
                },
                "id",
            )
            .await?;

        let templates: Vec<DocTemplateRow> = db::table("doc_templates")
            .filter(col("doc_type_id").eq(id) & col("is_active").eq(true))
            .order_by(col("id").asc())
            .get()
            .await?;
        for t in templates {
            let label = t.label.unwrap_or_else(|| label_from_filename(&t.filename));
            db::table("doc_templates")
                .insert(values! {
                    doc_type_id: new_id,
                    version: t.version,
                    filename: t.filename,
                    format: t.format,
                    content_bytes: t.content_bytes,
                    is_active: true,
                    label: label,
                    created_at: now.clone(),
                    updated_at: now.clone(),
                })
                .await?;
        }
        Ok((new_id, version, slug))
    })
    .await;

    match created {
        Ok((new_id, version, slug)) => {
            session.flash(
                "flash_ok",
                tr!("Version v{version} ({slug}) was created as inactive, with its active templates. Activate it when it is ready to use.", "Versi v{version} ({slug}) dibuat dalam keadaan nonaktif beserta template aktifnya. \
                     Aktifkan setelah siap dipakai."
                ),
            );
            Ok(Redirect::to(format!("/admin/doc-types/{new_id}")))
        }
        Err(e) if db::is_unique_violation(&e) => {
            tracing::warn!(doc_type_id = id, error = %e, "Gagal membuat versi baru: bentrok unik");
            session.flash(
                "flash_error",
                pick(
                    "The new version was not created: the next slug or version number is already used. Reload the page and try again, or change the slug that clashes.",
                    "Gagal membuat versi baru: slug atau nomor versi berikutnya sudah dipakai. \
                     Muat ulang halaman lalu coba lagi, atau ganti slug yang bentrok.",
                ),
            );
            Ok(Redirect::to("/admin/doc-types"))
        }
        Err(e) => Err(e),
    }
}

/// What the row editor edits: the schema without `filename_template` (it has its own panel).
#[derive(Serialize)]
struct EditorSchema<'a> {
    fields: &'a [crate::domain::schema::FieldDef],
    photo_sections: &'a [crate::domain::schema::PhotoSectionDef],
    image_rules: &'a crate::domain::schema::ImageRules,
}

/// JSON for a `<script type="application/json">` element, printed with `|safe`. `<`, `>`, and `&`
/// only occur inside JSON strings, where `\u003c`… mean the same, so text such as `</script>` in
/// a label cannot end the element. `null` when there is no schema the editor can read.
fn editor_schema_json(schema: Option<&DocSchema>) -> String {
    let json = schema
        .map(|s| {
            serde_json::to_string(&EditorSchema {
                fields: &s.fields,
                photo_sections: &s.photo_sections,
                image_rules: &s.image_rules,
            })
            .unwrap_or_else(|_| "null".into())
        })
        .unwrap_or_else(|| "null".into());
    json.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
}

pub async fn doc_types_new(session: Session) -> View {
    let flash_ok: Option<String> = session.get("flash_ok");
    let flash_error: Option<String> = session.get("flash_error");
    view(
        "admin.doc_type_new",
        data! {
            active_nav => "doc_types",
            schema_data => editor_schema_json(Some(&DocSchema::default())),
            flash_ok,
            flash_error,
        },
    )
}

/// Whether the request comes from the editor script (`Accept: application/json`), which wants
/// [`form_failed`] / [`form_saved`] as JSON instead of a redirect with a flash.
fn wants_json(request: &Request) -> bool {
    request.wants_json()
}

/// A refused doc type form: `422 {"error"}` for the editor script, which keeps the rows on the
/// page, else a redirect to `back` with the error flashed.
fn form_failed(json: bool, session: &Session, back: &str, error: String) -> Response {
    if json {
        return Response::new(Json(serde_json::json!({ "error": error })))
            .with_status(StatusCode::UNPROCESSABLE_ENTITY);
    }
    session.flash("flash_error", error);
    Redirect::to(back.to_string()).into_response()
}

/// A saved doc type form: the message is flashed either way; the editor script gets
/// `200 {"redirect"}` and goes there itself.
fn form_saved(json: bool, session: &Session, to: String, message: String) -> Response {
    session.flash("flash_ok", message);
    if json {
        return Json(serde_json::json!({ "redirect": to })).into_response();
    }
    Redirect::to(to).into_response()
}

pub async fn doc_types_store(session: Session, request: Request) -> laravel::Result<Response> {
    let json = wants_json(&request);
    let form = request.parse::<CreateDocTypeInput>()?;
    let slug = form.slug.trim().to_ascii_lowercase();
    if let Err(e) = validate_key(&slug, "slug") {
        return Ok(form_failed(json, &session, "/admin/doc-types/new", e.to_string()));
    }

    let exists = db::table("doc_types")
        .filter(col("slug").eq(&slug))
        .exists()
        .await?;
    if exists {
        return Ok(form_failed(
            json,
            &session,
            "/admin/doc-types/new",
            tr!("Slug '{slug}' is already registered.", "Slug '{slug}' sudah terdaftar."),
        ));
    }

    let schema_text = form.schema_text.as_deref().unwrap_or("").trim();
    let schema = if schema_text.is_empty() {
        DocSchema::default()
    } else {
        match DocSchema::from_json_or_yaml(schema_text) {
            Ok(s) => s,
            Err(e) => {
                // Also support pasting full PortableDocConfig YAML
                match PortableDocConfig::from_json_or_yaml(schema_text) {
                    Ok(cfg) => cfg.schema,
                    Err(_) => {
                        return Ok(form_failed(
                            json,
                            &session,
                            "/admin/doc-types",
                            schema_error_message(&e),
                        ));
                    }
                }
            }
        }
    };

    if let Some(error) = schema_filename_error(&schema) {
        return Ok(form_failed(json, &session, "/admin/doc-types", error));
    }

    let output_format = OutputFormat::from_str_loose(&form.output_format);
    let input_mode = InputMode::from_str_loose(&form.input_mode);
    let schema_json = schema.to_json_pretty().unwrap_or_else(|_| "{}".into());
    let now = laravel::now();

    let id: i64 = db::table("doc_types")
        .insert_get_id(
            values! {
                slug: slug.clone(),
                name: form.name.trim(),
                description: form.description.unwrap_or_default(),
                output_format: output_format.as_str(),
                input_mode: input_mode.as_str(),
                schema_json: schema_json,
                is_active: true,
                family: slug.clone(),
                version: 1,
                created_at: now.clone(),
                updated_at: now.clone(),
            },
            "id",
        )
        .await?;

    // Provision a clean minimal starter template so the new document type works immediately
    match output_format {
        OutputFormat::Pdf => {
            let _ = save_new_template(
                id,
                &format!("{slug}.typ"),
                "typst",
                STARTER_LABEL,
                STARTER_D2P_TYPST.as_bytes().to_vec(),
            )
            .await;
        }
        OutputFormat::Docx => {
            if let Ok(bytes) = build_starter_docx() {
                let _ =
                    save_new_template(id, &format!("{slug}.docx"), "docx", STARTER_LABEL, bytes)
                        .await;
            }
        }
    }

    Ok(form_saved(
        json,
        &session,
        format!("/admin/doc-types/{id}"),
        pick("The new document type was created with a minimal template that is ready to use. You can upload/edit the template below.", "Tipe dokumen baru berhasil dibuat beserta template minimal siap pakai. Anda bisa \
         langsung upload/edit template di bawah.")
            .to_string(),
    ))
}

/// YAML for the "Mode lanjutan" textarea: the whole schema without `filename_template`, which
/// has its own panel. Saving YAML without that key keeps the stored pattern, so a stale page cannot
/// overwrite it. The schema goes through a generic value, so keys added to [`DocSchema`] later are
/// shown too. An unparsable schema is shown as stored (minus the key when it is a JSON object).
fn schema_yaml_for_form(schema: Option<&DocSchema>, raw_json: &str) -> String {
    if let Some(s) = schema
        && let Ok(mut value) = yaml_serde::to_value(s)
    {
        if let Some(map) = value.as_mapping_mut() {
            map.shift_remove("filename_template");
        }
        if let Ok(yaml) = yaml_serde::to_string(&value) {
            return yaml;
        }
    }
    match serde_json::from_str::<serde_json::Value>(raw_json) {
        Ok(serde_json::Value::Object(mut map)) => {
            map.remove("filename_template");
            serde_json::to_string_pretty(&map).unwrap_or_else(|_| raw_json.to_string())
        }
        _ => raw_json.to_string(),
    }
}

/// `filename_template` of a stored `schema_json`, read as plain JSON so a schema that
/// [`DocSchema::from_json`] refuses still gives its pattern back.
fn stored_filename_template(schema_json: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(schema_json)
        .ok()?
        .get("filename_template")?
        .as_str()
        .map(str::to_string)
}

pub async fn doc_types_edit(
    Params(id): Params<i64>,
    Query(query): Query<DocTypeEditQuery>,
    session: Session,
) -> laravel::Result<View> {
    let doc: AdminDocTypeView = db::table("doc_types")
        .select(DOC_TYPE_VIEW_COLUMNS)
        .find_or_fail(id)
        .await?;

    let schema = DocSchema::from_json(&doc.schema_json).ok();
    let schema_yaml = schema_yaml_for_form(schema.as_ref(), &doc.schema_json);
    let schema_data = editor_schema_json(schema.as_ref());

    let mut templates: Vec<AdminTemplateMetaView> = db::table("doc_templates")
        .select(TEMPLATE_META_COLUMNS)
        .filter(col("doc_type_id").eq(id))
        .order_by(col("format").asc())
        .order_by(col("version").desc())
        .order_by(col("id").desc())
        .get()
        .await?;
    for t in &mut templates {
        if t.label.is_none() {
            t.label = Some(label_from_filename(&t.filename));
        }
    }
    let label_of = |t: &AdminTemplateMetaView| t.label.clone().unwrap_or_default();
    let output_format = OutputFormat::from_str_loose(&doc.output_format);
    let tpl_format = output_format.template_format();

    // Preview panel: templates of the output format, active ones first, newest first.
    let mut preview_templates: Vec<AdminTemplateMetaView> = templates
        .iter()
        .filter(|t| t.format == tpl_format)
        .cloned()
        .collect();
    preview_templates.sort_by_key(|t| (!t.is_active, std::cmp::Reverse((t.version, t.id))));
    let preview_template_id = preview_templates.first().map(|t| t.id);

    // Upload form: prefilled with the newest active template of the output format, so uploading a
    // fixed file replaces it unless the admin types another label.
    let newest_active_label = |format: &str| {
        templates
            .iter()
            .filter(|t| t.is_active && t.format == format)
            .max_by_key(|t| (t.version, t.id))
            .map(label_of)
            .unwrap_or_default()
    };
    let upload_label = newest_active_label(tpl_format);
    // The script swaps in the label for the chosen file's format (empty when it has none yet).
    let upload_labels = serde_json::json!({
        "typst": newest_active_label("typst"),
        "docx": newest_active_label("docx"),
    })
    .to_string();

    // Inline editor: the chosen Typst template, else the newest active one, else the newest one.
    let typst_templates: Vec<AdminTemplateMetaView> = templates
        .iter()
        .filter(|t| t.format == "typst")
        .cloned()
        .collect();
    let newest = |active_only: bool| {
        typst_templates
            .iter()
            .filter(|t| !active_only || t.is_active)
            .max_by_key(|t| (t.version, t.id))
    };
    let editor_template = query
        .template
        .and_then(|tid| typst_templates.iter().find(|t| t.id == tid))
        .or_else(|| newest(true))
        .or_else(|| newest(false));
    let editor_template_id = editor_template.map(|t| t.id);
    // The editor's Preview button needs a stored Typst template of a PDF version.
    let editor_previewable = output_format == OutputFormat::Pdf && editor_template_id.is_some();
    let editor_label = editor_template
        .map(label_of)
        .unwrap_or_else(|| STARTER_LABEL.to_string());
    let editor_filename = editor_template
        .map(|t| t.filename.clone())
        .unwrap_or_else(|| format!("{}.typ", doc.slug));
    let editor_source = match editor_template_id {
        Some(tid) => {
            let bytes: Option<Vec<u8>> = db::table("doc_templates")
                .filter(col("id").eq(tid))
                .value("content_bytes")
                .await?;
            bytes.and_then(|b| String::from_utf8(b).ok())
        }
        None => None,
    }
    .unwrap_or_else(|| STARTER_D2P_TYPST.to_string());

    // Filename pattern form: placeholders and an example computed here (WIB now, sample creator).
    let schema = schema.unwrap_or_default();
    let filename_pattern = schema
        .filename_template
        .clone()
        .unwrap_or_else(|| DEFAULT_FILENAME_TEMPLATE.to_string());
    let filename_placeholders = filename_placeholders(&schema);
    let mut example_labels: Vec<(String, i64)> = templates
        .iter()
        .filter(|t| t.is_active && t.format == tpl_format)
        .map(|t| (label_of(t), t.id))
        .collect();
    example_labels.sort();
    let example_template = example_labels
        .into_iter()
        .next()
        .map(|(label, _)| label)
        .unwrap_or_else(|| STARTER_LABEL.to_string());
    let ts = wib_timestamp(chrono::Utc::now());
    let mut sample_fields: BTreeMap<String, String> = schema
        .fields
        .iter()
        .map(|f| (f.key.clone(), f.sample()))
        .collect();
    // The legacy placeholders, filled like a real document does.
    for (key, value) in [
        ("generated_by", "Nama Pembuat"),
        ("author", "Nama Pembuat"),
        ("discord_id", "123456789"),
    ] {
        sample_fields.entry(key.into()).or_insert_with(|| value.into());
    }
    let vars = FilenameVars {
        slug: &doc.slug,
        versi: doc.version,
        template: &example_template,
        ts: &ts,
        pembuat: "Nama Pembuat",
        username: "username",
    };
    let filename_example = schema.render_filename(&vars, &sample_fields, output_format.extension());
    let filename_live = filename_live_data(&schema, &vars, &sample_fields, output_format.extension());

    let flash_ok: Option<String> = session.get("flash_ok");
    let flash_error: Option<String> = session.get("flash_error");

    Ok(view(
        "admin.doc_type_edit",
        data! {
            active_nav => "doc_types",
            doc,
            schema_yaml,
            schema_data,
            templates,
            upload_label,
            upload_labels,
            typst_templates,
            editor_template_id,
            editor_label,
            editor_filename,
            editor_source,
            filename_pattern,
            filename_placeholders,
            filename_example,
            filename_live,
            preview_templates,
            preview_template_id,
            preview_photos => DEFAULT_PREVIEW_PHOTOS,
            preview_max_photos => MAX_PREVIEW_PHOTOS,
            editor_previewable,
            flash_ok,
            flash_error,
        },
    ))
}

/// What `filename_js.html` needs to show the file name while the pattern is typed, as JSON.
fn filename_live_data(
    schema: &DocSchema,
    vars: &FilenameVars,
    fields: &BTreeMap<String, String>,
    ext: &str,
) -> String {
    let date = format!("{}-{}", vars.ts.date_file, vars.ts.time_file);
    let mut samples = fields.clone();
    for (key, value) in [
        ("slug", vars.slug),
        ("versi", &vars.versi.to_string()),
        ("template", vars.template),
        ("tanggal", &vars.ts.date_file),
        ("jam", &vars.ts.time_file),
        ("pembuat", vars.pembuat),
        ("username", vars.username),
        ("date", &date),
        ("date_only", &vars.ts.date_file),
    ] {
        samples.insert(key.into(), value.into());
    }
    let optional: Vec<&str> = schema
        .fields
        .iter()
        .filter(|f| !f.required)
        .map(|f| f.key.as_str())
        .collect();
    serde_json::json!({
        "samples": samples,
        "optional": optional,
        "default": DEFAULT_FILENAME_TEMPLATE,
        "fallback": format!("{}-{date}", vars.slug),
        "max": MAX_FILENAME_CHARS,
        "ext": ext,
    })
    .to_string()
}

/// Built-in filename placeholders, this schema's field keys, then the legacy ones.
fn filename_placeholders(schema: &DocSchema) -> Vec<FilenamePlaceholderView> {
    let item = |name: &str, description: &str| FilenamePlaceholderView {
        name: format!("{{{name}}}"),
        description: description.to_string(),
    };
    let mut list = vec![
        item("slug", pick("slug of this version", "slug versi ini")),
        item("versi", pick("version number", "nomor versi")),
        item("template", pick("label of the chosen template", "label template yang dipilih")),
        item("tanggal", pick("date in WIB, for example 21-12-2026", "tanggal WIB, misalnya 21-12-2026")),
        item("jam", pick("time in WIB, for example 14-19", "jam WIB, misalnya 14-19")),
        item("pembuat", pick("creator's name from the whitelist", "nama pembuat dari whitelist")),
        item("username", pick("creator's platform username", "username platform pembuat")),
    ];
    list.extend(
        schema
            .fields
            .iter()
            .map(|f| item(&f.key, &tr!("field \"{}\"", "isian \"{}\"", f.label))),
    );
    list.push(item("date", pick("old: same as {tanggal}-{jam}", "lama: sama dengan {tanggal}-{jam}")));
    list.push(item("date_only", pick("old: same as {tanggal}", "lama: sama dengan {tanggal}")));
    list
}

/// Save the filename pattern into `schema_json`. Unknown placeholders are refused (listed in the
/// flash error, old pattern kept); an empty pattern resets to [`DEFAULT_FILENAME_TEMPLATE`].
pub async fn doc_types_filename(
    Params(id): Params<i64>,
    session: Session,
    request: Request,
) -> laravel::Result<Redirect> {
    let form = request.parse::<FilenamePatternInput>()?;
    let back = Redirect::to(format!("/admin/doc-types/{id}"));
    let doc: AdminDocTypeView = db::table("doc_types")
        .select(DOC_TYPE_VIEW_COLUMNS)
        .find_or_fail(id)
        .await?;
    let mut schema = match DocSchema::from_json(&doc.schema_json) {
        Ok(s) => s,
        Err(e) => {
            session.flash(
                "flash_error",
                tr!("The saved schema can't be read: {e}", "Schema tersimpan tidak bisa dibaca: {e}"),
            );
            return Ok(back);
        }
    };

    let typed = form.filename_template.unwrap_or_default();
    let pattern = match typed.trim() {
        "" => DEFAULT_FILENAME_TEMPLATE.to_string(),
        p => p.to_string(),
    };
    if let Some(error) = filename_pattern_error(&schema, &pattern) {
        session.flash("flash_error", error);
        return Ok(back);
    }

    schema.filename_template = Some(pattern.clone());
    let schema_json = schema
        .to_json_pretty()
        .map_err(|e| laravel::Error::msg(e.to_string()))?;
    db::table("doc_types")
        .filter(col("id").eq(id))
        .update(values! { schema_json: schema_json, updated_at: laravel::now() })
        .await?;
    session.flash("flash_ok", tr!("File name pattern saved: {pattern}", "Pola nama file disimpan: {pattern}"));
    Ok(back)
}

/// Why `pattern` cannot be saved as this schema's filename pattern: too long, or unknown
/// placeholders (listed). `None` when it is fine.
fn filename_pattern_error(schema: &DocSchema, pattern: &str) -> Option<String> {
    if pattern.chars().count() > MAX_FILENAME_PATTERN_CHARS {
        return Some(tr!("The file name pattern can have at most {MAX_FILENAME_PATTERN_CHARS} characters. The old pattern is still used.", "Pola nama file paling panjang {MAX_FILENAME_PATTERN_CHARS} karakter. Pola lama tetap \
             dipakai."
        ));
    }
    let unknown = schema.unknown_filename_placeholders(pattern);
    if unknown.is_empty() {
        return None;
    }
    let list = unknown
        .iter()
        .map(|u| format!("{{{u}}}"))
        .collect::<Vec<_>>()
        .join(", ");
    Some(tr!("Unknown placeholder: {list}. Check the spelling or use a placeholder from the list. The old pattern is still used.", "Placeholder tidak dikenal: {list}. Periksa ejaannya atau pakai placeholder dari daftar. \
         Pola lama tetap dipakai."
    ))
}

/// [`filename_pattern_error`] for the `filename_template` of a schema from the YAML/JSON form.
fn schema_filename_error(schema: &DocSchema) -> Option<String> {
    schema
        .filename_template
        .as_deref()
        .and_then(|pattern| filename_pattern_error(schema, pattern))
}

/// Save name, format, mode, description, and schema from the row editor (JSON from its script) or
/// the "Mode lanjutan" YAML form. Switching the output format to one without an active template
/// is allowed, with the same /start warning as turning off a template.
pub async fn doc_types_update(
    Params(id): Params<i64>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let json = wants_json(&request);
    let form = request.parse::<UpdateDocTypeInput>()?;
    let back = format!("/admin/doc-types/{id}");
    let stored: AdminDocTypeView = db::table("doc_types")
        .select(DOC_TYPE_VIEW_COLUMNS)
        .find_or_fail(id)
        .await?;
    let mut schema = match DocSchema::from_json_or_yaml(&form.schema_text) {
        Ok(s) => s,
        Err(e) => return Ok(form_failed(json, &session, &back, schema_error_message(&e))),
    };
    // YAML without `filename_template` keeps the stored pattern (set by the filename form).
    if schema.filename_template.is_none() {
        schema.filename_template = stored_filename_template(&stored.schema_json);
    }
    if let Some(error) = schema_filename_error(&schema) {
        return Ok(form_failed(json, &session, &back, error));
    }
    let output_format = OutputFormat::from_str_loose(&form.output_format);
    let input_mode = InputMode::from_str_loose(&form.input_mode);
    let schema_json = schema.to_json_pretty().unwrap_or_else(|_| "{}".into());

    db::table("doc_types")
        .filter(col("id").eq(id))
        .update(values! {
            name: form.name.trim(),
            description: form.description.unwrap_or_default(),
            output_format: output_format.as_str(),
            input_mode: input_mode.as_str(),
            schema_json: schema_json,
            updated_at: laravel::now(),
        })
        .await?;

    let mut message = pick("Fields saved.", "Isian tersimpan.").to_string();
    let format_changed = OutputFormat::from_str_loose(&stored.output_format) != output_format;
    if format_changed && !version_still_on_start(id).await? {
        message.push(' ');
        message.push_str(&NO_ACTIVE_TEMPLATE_WARNING);
    }
    Ok(form_saved(json, &session, back, message))
}

/// A refused or failed preview, always JSON: the panel script shows `error` in its dialog.
fn preview_failed(status: StatusCode, error: impl Into<String>) -> Response {
    Response::new(Json(serde_json::json!({ "error": error.into() }))).with_status(status)
}

/// Render a sample document of this version: the schema from the editor (default: stored), the
/// chosen template of the output format, optionally the unsaved Typst source from the inline
/// editor, and 1–6 sample photos. Writes nothing. PDF comes back inline with `X-Doc-Filename`,
/// DOCX as an attachment; errors are `{"error"}` with 422 (template error, or the render child
/// died: memory/CPU limit), 429 (busy), or 504 (too slow; the render child was killed).
pub async fn doc_types_preview(
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<Response> {
    let form = request.parse::<PreviewFormInput>()?;
    let invalid = |message: String| Ok(preview_failed(StatusCode::UNPROCESSABLE_ENTITY, message));
    let doc: DocTypeRow = db::table("doc_types")
        .select(DOC_TYPE_VIEW_COLUMNS)
        .find_or_fail(id)
        .await?;

    let schema_text = form
        .schema_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let source = form
        .template_source
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    for (text, what) in [(schema_text, "Schema"), (source, pick("Typst source", "Source Typst"))] {
        if text.is_some_and(|t| t.len() > MAX_PREVIEW_TEXT_BYTES) {
            return invalid(tr!("{what} is too large for a preview (at most {} KB).", "{what} terlalu besar untuk preview (maksimal {} KB).",
                MAX_PREVIEW_TEXT_BYTES / 1024
            ));
        }
    }
    let photos = match form.photos.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => DEFAULT_PREVIEW_PHOTOS,
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if (1..=MAX_PREVIEW_PHOTOS).contains(&n) => n,
            _ => {
                return invalid(tr!("The number of sample photos must be 1 to {MAX_PREVIEW_PHOTOS}.", "Jumlah foto contoh harus 1 sampai {MAX_PREVIEW_PHOTOS}."
                ));
            }
        },
    };

    let Some(template_id) = form
        .template_id
        .as_deref()
        .and_then(|v| v.trim().parse::<i64>().ok())
    else {
        return invalid(pick("Choose a template to preview.", "Pilih template untuk preview.").into());
    };
    let template: Option<DocTemplateRow> = db::table("doc_templates")
        .select([
            "id",
            "doc_type_id",
            "version",
            "filename",
            "format",
            "content_bytes",
            "is_active",
            "label",
        ])
        .filter(col("id").eq(template_id))
        .first()
        .await?;
    let Some(template) = template.filter(|t| t.doc_type_id == id) else {
        return invalid(pick("The template was not found in this version.", "Template tidak ditemukan di versi ini.").into());
    };
    let format = OutputFormat::from_str_loose(&doc.output_format);
    if template.format != format.template_format() {
        let (has, wants) = match format {
            OutputFormat::Pdf => ("Word", pick("PDF (Typst template)", "PDF (template Typst)")),
            OutputFormat::Docx => ("Typst", pick("DOCX (Word template)", "DOCX (template Word)")),
        };
        return invalid(tr!("This template is in {has} format, but this version produces {wants}. Choose another template or change the output format.", "Template ini berformat {has}, sedangkan versi ini menghasilkan {wants}. Pilih \
             template lain atau ubah format output."
        ));
    }

    let schema = match schema_text {
        Some(text) => match DocSchema::from_json_or_yaml(text) {
            Ok(mut schema) => {
                // The editor leaves the pattern out (it has its own panel): use the stored one.
                if schema.filename_template.is_none() {
                    schema.filename_template = stored_filename_template(&doc.schema_json);
                }
                schema
            }
            Err(e) => return invalid(schema_error_message(&e)),
        },
        None => match DocSchema::from_json(&doc.schema_json) {
            Ok(schema) => schema,
            Err(e) => {
                return invalid(tr!("The saved schema can't be read: {}", "Schema tersimpan tidak bisa dibaca: {}",
                    schema_error_message(&e)
                ));
            }
        },
    };

    let template_label = template
        .label
        .clone()
        .filter(|l| !l.trim().is_empty())
        .unwrap_or_else(|| label_from_filename(&template.filename));
    let template = match format {
        OutputFormat::Pdf => match source {
            Some(source) => PreviewTemplate::Typst(source.to_string()),
            None => match String::from_utf8(template.content_bytes) {
                Ok(source) => PreviewTemplate::Typst(source),
                Err(_) => return invalid(pick("This Typst template is not valid UTF-8 text.", "Template Typst ini bukan teks UTF-8 yang valid.").into()),
            },
        },
        OutputFormat::Docx => {
            if source.is_some() {
                return invalid(
                    pick("Source from the editor can only be used with a Typst template.", "Source dari editor hanya bisa dipakai dengan template Typst.").into(),
                );
            }
            PreviewTemplate::Docx(template.content_bytes)
        }
    };

    let rendered = render_preview(PreviewRequest {
        doc_type: doc,
        schema,
        template_label,
        template,
        photos,
    })
    .await;
    Ok(match rendered {
        Ok((bytes, filename, OutputFormat::Pdf)) => bytes
            .with_header(header::CONTENT_TYPE, "application/pdf")
            .with_header(
                header::CONTENT_DISPOSITION,
                format!("inline; filename=\"{filename}\""),
            )
            .with_header(header::CACHE_CONTROL, "no-store")
            .with_header("x-doc-filename", filename),
        Ok((bytes, filename, OutputFormat::Docx)) => Download::new(filename.clone(), bytes)
            .with_header(header::CACHE_CONTROL, "no-store")
            .with_header("x-doc-filename", filename)
            .into_response(),
        Err(error) => {
            let status = match error {
                PreviewError::Busy | PreviewError::Draining | PreviewError::RenderBusy => {
                    StatusCode::TOO_MANY_REQUESTS
                }
                PreviewError::Timeout => StatusCode::GATEWAY_TIMEOUT,
                PreviewError::Heavy | PreviewError::Template(_) | PreviewError::Invalid(_) => {
                    StatusCode::UNPROCESSABLE_ENTITY
                }
            };
            preview_failed(status, error.message())
        }
    })
}

pub async fn doc_types_toggle(
    Params(id): Params<i64>,
    session: Session,
) -> laravel::Result<Redirect> {
    let current: Option<bool> = db::table("doc_types")
        .filter(col("id").eq(id))
        .value("is_active")
        .await?;
    if let Some(active) = current {
        db::table("doc_types")
            .filter(col("id").eq(id))
            .update(values! { is_active: !active, updated_at: laravel::now() })
            .await?;
        session.flash("flash_ok", pick("Document type status updated.", "Status tipe dokumen diperbarui."));
    }
    Ok(Redirect::to("/admin/doc-types"))
}

pub async fn doc_types_delete(
    Params(id): Params<i64>,
    session: Session,
) -> laravel::Result<Redirect> {
    db::table("doc_types").filter(col("id").eq(id)).delete().await?;
    session.flash("flash_ok", pick("Document type deleted.", "Tipe dokumen dihapus."));
    Ok(Redirect::to("/admin/doc-types"))
}

/// Flash text for a schema the admin tried to save. [`SchemaError::Invalid`] already starts with
/// "Schema tidak valid:" (and, for a reserved field key, suggests a rename); parse errors get it.
fn schema_error_message(e: &SchemaError) -> String {
    match e {
        SchemaError::Invalid(_) => e.to_string(),
        _ => tr!("The schema is not valid: {e}", "Schema tidak valid: {e}"),
    }
}

// ==================== TEMPLATES ====================

/// Label typed by the admin, or the filename without extension when left empty.
fn label_or_filename(typed: Option<&str>, filename: &str) -> String {
    match typed.map(str::trim) {
        Some(label) if !label.is_empty() => label.to_string(),
        _ => label_from_filename(filename),
    }
}

/// Flash error for a label longer than [`MAX_LABEL_CHARS`] characters.
fn label_length_error(label: &str) -> Option<String> {
    (label.chars().count() > MAX_LABEL_CHARS).then(|| {
        tr!("A template label can have at most {MAX_LABEL_CHARS} characters. Nothing was changed.", "Label template paling panjang {MAX_LABEL_CHARS} karakter. Tidak ada yang diubah.")
    })
}

/// Label of a stored template; a missing one falls back to its filename without extension.
fn label_of_template(t: &AdminTemplateMetaView) -> String {
    t.label
        .clone()
        .unwrap_or_else(|| label_from_filename(&t.filename))
}

/// Active templates of `doc_type_id` in `format` labelled `label`, other than `except`.
async fn active_with_label(
    doc_type_id: i64,
    format: &str,
    label: &str,
    except: i64,
) -> laravel::Result<Vec<AdminTemplateMetaView>> {
    let rows: Vec<AdminTemplateMetaView> = db::table("doc_templates")
        .select(TEMPLATE_META_COLUMNS)
        .filter(
            col("doc_type_id").eq(doc_type_id)
                & col("format").eq(format)
                & col("is_active").eq(true),
        )
        .get()
        .await?;
    Ok(rows
        .into_iter()
        .filter(|t| t.id != except && label_of_template(t) == label)
        .collect())
}

pub async fn templates_upload(
    Params(doc_type_id): Params<i64>,
    session: Session,
    Valid(form): Valid<UploadTemplateInput>,
) -> laravel::Result<Redirect> {
    let filename = form.template_file.client_name().to_string();
    let lower = filename.to_ascii_lowercase();
    let tpl_format = if lower.ends_with(".docx") {
        "docx"
    } else if lower.ends_with(".typ") {
        "typst"
    } else {
        session.flash("flash_error", pick("The template file must end in .typ or .docx", "File template harus berekstensi .typ atau .docx"));
        return Ok(Redirect::to(format!("/admin/doc-types/{doc_type_id}")));
    };

    let bytes = form.template_file.bytes().await?;
    if bytes.is_empty() {
        session.flash("flash_error", pick("The template file is empty.", "File template kosong."));
        return Ok(Redirect::to(format!("/admin/doc-types/{doc_type_id}")));
    }

    let label = label_or_filename(form.label.as_deref(), &filename);
    if let Some(error) = label_length_error(&label) {
        session.flash("flash_error", error);
        return Ok(Redirect::to(format!("/admin/doc-types/{doc_type_id}")));
    }
    let (_, version) =
        save_new_template(doc_type_id, &filename, tpl_format, &label, bytes.to_vec())
            .await
            .map_err(|e| laravel::Error::msg(e.to_string()))?;

    let should_sync = form
        .sync_format
        .as_deref()
        .map(|v| v == "1" || v == "on" || v == "true")
        .unwrap_or(false);
    if should_sync {
        let out_fmt = if tpl_format == "docx" { "docx" } else { "pdf" };
        db::table("doc_types")
            .filter(col("id").eq(doc_type_id))
            .update(values! {
                output_format: out_fmt,
                updated_at: laravel::now(),
            })
            .await?;
    }

    session.flash(
        "flash_ok",
        tr!("Template '{filename}' (v{version}, label \"{label}\") was uploaded and activated. Other active templates with the same label were deactivated.", "Template '{filename}' (v{version}, label \"{label}\") berhasil diunggah dan \
             diaktifkan. Template aktif lain berlabel sama dinonaktifkan."
        ),
    );
    Ok(Redirect::to(format!("/admin/doc-types/{doc_type_id}")))
}

pub async fn templates_save_typst(
    Params(doc_type_id): Params<i64>,
    session: Session,
    request: Request,
) -> laravel::Result<Redirect> {
    let form = request.parse::<SaveTypstSourceInput>()?;
    let source = form.typst_source.trim();
    if source.is_empty() {
        session.flash("flash_error", pick("The Typst template can't be empty.", "Isi template Typst tidak boleh kosong."));
        return Ok(Redirect::to(format!("/admin/doc-types/{doc_type_id}")));
    }

    // The template being edited must belong to this version and be Typst.
    let edited: Option<AdminTemplateMetaView> = match form
        .template_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        None => None,
        Some(raw) => {
            let found: Option<AdminTemplateMetaView> = match raw.parse::<i64>() {
                Ok(tid) => {
                    db::table("doc_templates")
                        .select(TEMPLATE_META_COLUMNS)
                        .filter(col("id").eq(tid))
                        .first()
                        .await?
                }
                Err(_) => None,
            };
            match found {
                Some(t) if t.doc_type_id == doc_type_id && t.format == "typst" => Some(t),
                _ => {
                    session.flash(
                        "flash_error",
                        pick("The template being edited was not found or is not a Typst template of this version.", "Template yang diedit tidak ditemukan atau bukan template Typst versi ini."),
                    );
                    return Ok(Redirect::to(format!("/admin/doc-types/{doc_type_id}")));
                }
            }
        }
    };

    let fallback_name = edited
        .as_ref()
        .map(|t| t.filename.clone())
        .unwrap_or_else(|| "template.typ".to_string());
    let raw_name = form.filename.as_deref().unwrap_or("").trim();
    let filename = if raw_name.is_empty() {
        fallback_name
    } else if raw_name.to_ascii_lowercase().ends_with(".typ") {
        raw_name.to_string()
    } else {
        format!("{raw_name}.typ")
    };

    let label = label_or_filename(form.label.as_deref(), &filename);
    if let Some(error) = label_length_error(&label) {
        session.flash("flash_error", error);
        return Ok(Redirect::to(format!("/admin/doc-types/{doc_type_id}")));
    }
    let (_, version) =
        save_new_template(doc_type_id, &filename, "typst", &label, source.as_bytes().to_vec())
            .await
            .map_err(|e| laravel::Error::msg(e.to_string()))?;

    session.flash(
        "flash_ok",
        tr!("Typst template '{filename}' (v{version}, label \"{label}\") was saved & activated.", "Template Typst '{filename}' (v{version}, label \"{label}\") berhasil disimpan & \
             diaktifkan."
        ),
    );
    Ok(Redirect::to(format!("/admin/doc-types/{doc_type_id}")))
}

pub async fn templates_delete(
    Params(template_id): Params<i64>,
    session: Session,
) -> laravel::Result<Redirect> {
    let row: TemplateDownloadRow = db::table("doc_templates")
        .select(["filename", "format", "doc_type_id", "content_bytes"])
        .find_or_fail(template_id)
        .await?;
    db::table("doc_templates")
        .filter(col("id").eq(template_id))
        .delete()
        .await?;
    session.flash("flash_ok", tr!("Template '{}' deleted.", "Template '{}' dihapus.", row.filename));
    Ok(Redirect::to(format!("/admin/doc-types/{}", row.doc_type_id)))
}

/// Old route: same as [`templates_toggle`] now that several templates may be active.
pub async fn templates_activate(
    params: Params<i64>,
    session: Session,
) -> laravel::Result<Redirect> {
    templates_toggle(params, session).await
}

/// Turn one template on or off. Turning it on deactivates the other active templates with its
/// label and format (one active template per label, as [`save_new_template`] keeps); other
/// labels are untouched. Turning off the last template `/start` can use of an active version
/// is allowed, with a warning.
pub async fn templates_toggle(
    Params(template_id): Params<i64>,
    session: Session,
) -> laravel::Result<Redirect> {
    let row: AdminTemplateMetaView = db::table("doc_templates")
        .select(TEMPLATE_META_COLUMNS)
        .find_or_fail(template_id)
        .await?;
    let label = label_of_template(&row);
    let active = !row.is_active;
    db::transaction(async |_tx| {
        let now = laravel::now();
        if active {
            let same = active_with_label(row.doc_type_id, &row.format, &label, row.id).await?;
            let ids: Vec<i64> = same.iter().map(|t| t.id).collect();
            if !ids.is_empty() {
                db::table("doc_templates")
                    .filter(col("id").is_in(ids))
                    .update(values! { is_active: false, updated_at: now.clone() })
                    .await?;
            }
        }
        db::table("doc_templates")
            .filter(col("id").eq(template_id))
            .update(values! { is_active: active, updated_at: now })
            .await?;
        Ok::<_, laravel::Error>(())
    })
    .await?;
    let state = if active {
        pick("activated", "diaktifkan")
    } else {
        pick("deactivated", "dinonaktifkan")
    };
    let mut message = tr!("Template \"{label}\" {state}.", "Template \"{label}\" {state}.");
    if !active && !version_still_on_start(row.doc_type_id).await? {
        message.push(' ');
        message.push_str(&NO_ACTIVE_TEMPLATE_WARNING);
    }
    session.flash("flash_ok", message);
    Ok(Redirect::to(format!(
        "/admin/doc-types/{}",
        row.doc_type_id
    )))
}

/// `false` when version `doc_type_id` is active but has no active template of the format its
/// output needs, so `/start` no longer lists it.
async fn version_still_on_start(doc_type_id: i64) -> laravel::Result<bool> {
    let doc: AdminDocTypeView = db::table("doc_types")
        .select(DOC_TYPE_VIEW_COLUMNS)
        .find_or_fail(doc_type_id)
        .await?;
    if !doc.is_active {
        return Ok(true);
    }
    let tpl_format = OutputFormat::from_str_loose(&doc.output_format).template_format();
    db::table("doc_templates")
        .filter(
            col("doc_type_id").eq(doc_type_id)
                & col("format").eq(tpl_format)
                & col("is_active").eq(true),
        )
        .exists()
        .await
}

/// Rename a template; an empty label falls back to its filename without extension. An active
/// template cannot take the label of another active template of its version and format.
pub async fn templates_label(
    Params(template_id): Params<i64>,
    session: Session,
    request: Request,
) -> laravel::Result<Redirect> {
    let form = request.parse::<TemplateLabelInput>()?;
    let row: AdminTemplateMetaView = db::table("doc_templates")
        .select(TEMPLATE_META_COLUMNS)
        .find_or_fail(template_id)
        .await?;
    let back = Redirect::to(format!("/admin/doc-types/{}", row.doc_type_id));
    let label = label_or_filename(form.label.as_deref(), &row.filename);
    if let Some(error) = label_length_error(&label) {
        session.flash("flash_error", error);
        return Ok(back);
    }
    if row.is_active
        && !active_with_label(row.doc_type_id, &row.format, &label, row.id)
            .await?
            .is_empty()
    {
        session.flash(
            "flash_error",
            tr!("Label \"{label}\" is already used by another active template of this version. The old label is kept.", "Label \"{label}\" sudah dipakai template aktif lain di versi ini. Label lama \
                 tetap dipakai."
            ),
        );
        return Ok(back);
    }
    db::table("doc_templates")
        .filter(col("id").eq(template_id))
        .update(values! { label: label.clone(), updated_at: laravel::now() })
        .await?;
    session.flash(
        "flash_ok",
        tr!("Template label changed to \"{label}\".", "Label template diubah menjadi \"{label}\"."),
    );
    Ok(Redirect::to(format!(
        "/admin/doc-types/{}",
        row.doc_type_id
    )))
}

pub async fn templates_download(Params(template_id): Params<i64>) -> laravel::Result<Download> {
    let row: TemplateDownloadRow = db::table("doc_templates")
        .select(["filename", "format", "doc_type_id", "content_bytes"])
        .find_or_fail(template_id)
        .await?;
    let _ = row.format;
    let _ = row.doc_type_id;
    Ok(Download::new(row.filename, row.content_bytes))
}

pub async fn starter_d2p_typ() -> Download {
    Download::new("d2p_starter.typ", STARTER_D2P_TYPST)
}

pub async fn starter_d2p_docx() -> laravel::Result<Download> {
    let bytes = build_starter_docx().map_err(|e| laravel::Error::msg(e.to_string()))?;
    Ok(Download::new("d2p_starter.docx", bytes))
}

pub async fn starter_d2p_schema() -> Download {
    Download::new("d2p_schema.yaml", STARTER_D2P_SCHEMA_YAML)
}

// ==================== USERS ====================

pub async fn users_index(session: Session) -> laravel::Result<View> {
    let users: Vec<AdminUserView> = db::table("discord_users")
        .select([
            "id",
            "discord_user_id",
            "username",
            "full_name",
            "role",
            "is_allowed",
        ])
        .order_by(col("id").asc())
        .get()
        .await?;
    let users: Vec<AdminUserDisplay> = users.into_iter().map(Into::into).collect();
    let flash_ok: Option<String> = session.get("flash_ok");
    let flash_error: Option<String> = session.get("flash_error");
    Ok(view(
        "admin.users",
        data! {
            active_nav => "users",
            users,
            flash_ok,
            flash_error,
        },
    ))
}

pub async fn users_store(session: Session, request: Request) -> laravel::Result<Redirect> {
    let form = request.parse::<AddUserInput>()?;
    let platform = match form.platform.as_deref() {
        None => Some(Platform::Discord),
        Some(value) => Platform::parse(value),
    };
    let Some(platform) = platform else {
        session.flash("flash_error", pick("Choose the Discord or Telegram platform.", "Pilih platform Discord atau Telegram."));
        return Ok(Redirect::to("/admin/users"));
    };
    let id = form.user_id.trim();
    if id.is_empty() || id.len() > MAX_USER_ID_DIGITS || !id.chars().all(|c| c.is_ascii_digit()) {
        session.flash(
            "flash_error",
            tr!("The {} ID must be a number, not a username.", "ID {} harus berupa angka, bukan username.", platform.label()),
        );
        return Ok(Redirect::to("/admin/users"));
    }
    let user_key = platform.key(id);
    let role = if form.role == "admin" { "admin" } else { "user" };
    let now = laravel::now();

    let exists = db::table("discord_users")
        .filter(col("discord_user_id").eq(&user_key))
        .exists()
        .await?;
    if exists {
        db::table("discord_users")
            .filter(col("discord_user_id").eq(&user_key))
            .update(values! {
                full_name: form.full_name,
                role: role,
                is_allowed: true,
                updated_at: now,
            })
            .await?;
    } else {
        db::table("discord_users")
            .insert(values! {
                discord_user_id: user_key,
                username: Option::<String>::None,
                full_name: form.full_name,
                role: role,
                is_allowed: true,
                created_at: now.clone(),
                updated_at: now,
            })
            .await?;
    }
    session.flash("flash_ok", pick("Whitelist user saved.", "User whitelist berhasil disimpan."));
    Ok(Redirect::to("/admin/users"))
}

pub async fn users_toggle(Params(id): Params<i64>, session: Session) -> laravel::Result<Redirect> {
    let current: Option<bool> = db::table("discord_users")
        .filter(col("id").eq(id))
        .value("is_allowed")
        .await?;
    if let Some(allowed) = current {
        db::table("discord_users")
            .filter(col("id").eq(id))
            .update(values! { is_allowed: !allowed, updated_at: laravel::now() })
            .await?;
        session.flash("flash_ok", pick("User access updated.", "Status akses user diperbarui."));
    }
    Ok(Redirect::to("/admin/users"))
}

pub async fn users_role(
    Params(id): Params<i64>,
    session: Session,
    request: Request,
) -> laravel::Result<Redirect> {
    let form = request.parse::<UpdateRoleInput>()?;
    let role = if form.role == "admin" { "admin" } else { "user" };
    db::table("discord_users")
        .filter(col("id").eq(id))
        .update(values! { role: role, updated_at: laravel::now() })
        .await?;
    session.flash("flash_ok", pick("User role updated.", "Role user diperbarui."));
    Ok(Redirect::to("/admin/users"))
}

pub async fn users_name(
    Params(id): Params<i64>,
    session: Session,
    request: Request,
) -> laravel::Result<Redirect> {
    let form = request.parse::<UpdateNameInput>()?;
    let clean = form.full_name.trim();
    db::table("discord_users")
        .filter(col("id").eq(id))
        .update(values! {
            full_name: if clean.is_empty() { None } else { Some(clean.to_string()) },
            updated_at: laravel::now(),
        })
        .await?;
    session.flash("flash_ok", pick("Document creator name (whitelist) updated.", "Nama pembuat dokumen (whitelist) diperbarui."));
    Ok(Redirect::to("/admin/users"))
}

pub async fn users_delete(Params(id): Params<i64>, session: Session) -> laravel::Result<Redirect> {
    db::table("discord_users").filter(col("id").eq(id)).delete().await?;
    session.flash("flash_ok", pick("User removed from the whitelist.", "User dihapus dari whitelist."));
    Ok(Redirect::to("/admin/users"))
}

// ==================== LOGS ====================

pub async fn logs_index(session: Session) -> laravel::Result<View> {
    let rows: Vec<AdminLogView> = db::table("generation_logs")
        .select([
            "id",
            "discord_user_id",
            "doc_type_slug",
            "output_format",
            "photo_count",
            "duration_ms",
            "status",
            "error_message",
            "metrics_json",
            "file_ref",
        ])
        .order_by(col("id").desc())
        .limit(100)
        .get()
        .await?;
    let logs = enrich_logs(rows).await?;
    let flash_error: Option<String> = session.get("flash_error");

    Ok(view(
        "admin.logs",
        data! {
            active_nav => "logs",
            logs,
            flash_error,
        },
    ))
}

/// Download the log's document again. For Discord the browser goes to a fresh link and the file
/// never passes through this server; Telegram's file URLs contain the bot token, so those files are
/// fetched here and passed on.
pub async fn logs_download(
    Params(id): Params<i64>,
    session: Session,
    discord: Inject<DiscordClient>,
    telegram: Inject<TelegramClient>,
) -> laravel::Result<Response> {
    let row: Option<LogFileRow> = db::table("generation_logs")
        .select(["filename", "file_platform", "file_ref"])
        .filter(col("id").eq(id))
        .first()
        .await?;
    let failure = match row.and_then(|r| SentLogFile::of(&r)) {
        Some(SentLogFile::Discord(sent)) => match discord.sent_file_url(&sent).await {
            // The link is signed and short-lived; do not keep it, nor tell Discord this admin's
            // address.
            Ok(url) => {
                return Ok(Redirect::to(url)
                    .into_response()
                    .with_header("cache-control", "no-store")
                    .with_header("referrer-policy", "no-referrer"));
            }
            Err(err) => err.to_string(),
        },
        Some(SentLogFile::Telegram(..)) if !telegram.is_configured() => {
            pick("This document was sent through Telegram, but TELEGRAM_BOT_TOKEN is empty.", "Dokumen ini dikirim lewat Telegram, tapi TELEGRAM_BOT_TOKEN sedang kosong.").into()
        }
        Some(SentLogFile::Telegram(sent, filename)) => {
            match telegram.download(&sent.file_id).await {
                Ok(bytes) => {
                    return Ok(Download::new(filename, bytes)
                        .into_response()
                        .with_header("cache-control", "no-store"));
                }
                Err(err) => tr!("The document can't be fetched: {err}", "Dokumen tidak bisa diambil: {err}"),
            }
        }
        None => FILE_NOT_RECORDED.into(),
    };
    tracing::warn!(log_id = id, error = %failure, "Document can't be downloaded again");
    session.flash("flash_error", failure);
    Ok(Redirect::to("/admin/logs").into_response())
}

/// Where a log's document was sent, with its name where the platform doesn't keep it.
enum SentLogFile {
    Discord(SentFile),
    Telegram(SentDocument, String),
}

impl SentLogFile {
    fn of(row: &LogFileRow) -> Option<Self> {
        let file_ref = row.file_ref.as_deref()?;
        match Platform::parse(row.file_platform.as_deref()?)? {
            Platform::Discord => SentFile::from_file_ref(file_ref).map(Self::Discord),
            Platform::Telegram => {
                let name = row.filename.clone().unwrap_or_else(|| "dokumen".into());
                SentDocument::from_file_ref(file_ref).map(|sent| Self::Telegram(sent, name))
            }
        }
    }
}
