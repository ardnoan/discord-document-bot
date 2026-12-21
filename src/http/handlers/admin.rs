use std::collections::HashMap;

use laravel::config::Section;
use laravel::db::{self, col, values};
use laravel::http::{Download, UploadedFile};
use laravel::prelude::*;
use laravel::rate_limit::{self, Limit};
use laravel::time::ToSpan;
use laravel::view::View;
use serde::Serialize;
use subtle::ConstantTimeEq;

use crate::config::services::{BotSettings, WEAK_ADMIN_PASSWORD_MESSAGE, admin_password_is_weak};
use crate::domain::schema::{DocSchema, InputMode, OutputFormat, PortableDocConfig, validate_key};
use crate::services::bot_handler::{label_from_filename, save_new_template};
use crate::services::doc_service::{GenerationMetrics, PhotoTiming};
use crate::services::docx_gen::build_starter_docx;
use crate::services::seeder::{STARTER_D2P_SCHEMA_YAML, STARTER_D2P_TYPST};

/// Label of the starter template created together with a new document type.
const STARTER_LABEL: &str = "Standar";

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
}

#[derive(Debug, Clone, db::FromRow, Serialize)]
pub struct AdminTemplateMetaView {
    pub id: i64,
    pub doc_type_id: i64,
    pub version: i32,
    pub filename: String,
    pub format: String,
    pub is_active: bool,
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
}

#[laravel::input]
pub struct SaveTypstSourceInput {
    pub filename: Option<String>,
    pub typst_source: String,
}

#[laravel::input]
pub struct AddUserInput {
    pub discord_user_id: String,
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
    pub discord_user_id: String,
    pub creator_name: Option<String>,
    pub creator_username: Option<String>,
    pub doc_type_slug: String,
    pub output_format: String,
    pub photo_count: i32,
    pub duration_ms: i64,
    pub status: String,
    pub error_message: Option<String>,
    pub metrics: Option<AdminLogMetricsView>,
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
                discord_user_id: r.discord_user_id,
                creator_name,
                creator_username,
                doc_type_slug: r.doc_type_slug,
                output_format: r.output_format,
                photo_count: r.photo_count,
                duration_ms: r.duration_ms,
                status: r.status,
                error_message: r.error_message,
                metrics,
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
            format!("Terlalu banyak percobaan login. Coba lagi dalam {minutes} menit."),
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
    session.flash("flash_error", "Password admin salah.");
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
        .select([
            "id",
            "slug",
            "name",
            "description",
            "output_format",
            "input_mode",
            "schema_json",
            "is_active",
        ])
        .order_by(col("id").asc())
        .get()
        .await?;
    let flash_ok: Option<String> = session.get("flash_ok");
    let flash_error: Option<String> = session.get("flash_error");
    Ok(view(
        "admin.doc_types",
        data! {
            active_nav => "doc_types",
            docs,
            flash_ok,
            flash_error,
        },
    ))
}

pub async fn doc_types_new(session: Session) -> View {
    let flash_ok: Option<String> = session.get("flash_ok");
    let flash_error: Option<String> = session.get("flash_error");
    view(
        "admin.doc_type_new",
        data! {
            active_nav => "doc_types",
            flash_ok,
            flash_error,
        },
    )
}

pub async fn doc_types_store(session: Session, request: Request) -> laravel::Result<Redirect> {
    let form = request.parse::<CreateDocTypeInput>()?;
    let slug = form.slug.trim().to_ascii_lowercase();
    if let Err(e) = validate_key(&slug, "slug") {
        session.flash("flash_error", e.to_string());
        return Ok(Redirect::to("/admin/doc-types/new"));
    }

    let exists = db::table("doc_types")
        .filter(col("slug").eq(&slug))
        .exists()
        .await?;
    if exists {
        session.flash("flash_error", format!("Slug '{slug}' sudah terdaftar."));
        return Ok(Redirect::to("/admin/doc-types/new"));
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
                        session.flash("flash_error", format!("Schema tidak valid: {e}"));
                        return Ok(Redirect::to("/admin/doc-types"));
                    }
                }
            }
        }
    };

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

    session.flash(
        "flash_ok",
        "Tipe dokumen baru berhasil dibuat beserta template minimal siap pakai. Anda bisa langsung upload/edit template di bawah.",
    );
    Ok(Redirect::to(format!("/admin/doc-types/{id}")))
}

pub async fn doc_types_edit(Params(id): Params<i64>, session: Session) -> laravel::Result<View> {
    let doc: AdminDocTypeView = db::table("doc_types")
        .select([
            "id",
            "slug",
            "name",
            "description",
            "output_format",
            "input_mode",
            "schema_json",
            "is_active",
        ])
        .find_or_fail(id)
        .await?;

    let schema_yaml = DocSchema::from_json(&doc.schema_json)
        .and_then(|s| s.to_yaml())
        .unwrap_or_else(|_| doc.schema_json.clone());

    let templates: Vec<AdminTemplateMetaView> = db::table("doc_templates")
        .select(["id", "doc_type_id", "version", "filename", "format", "is_active"])
        .filter(col("doc_type_id").eq(id))
        .order_by(col("format").asc())
        .order_by(col("version").desc())
        .get()
        .await?;

    // Load active Typst template source for inline editing in the browser
    let active_typst_row: Option<TemplateDownloadRow> = db::table("doc_templates")
        .select(["filename", "format", "doc_type_id", "content_bytes"])
        .filter(
            col("doc_type_id").eq(id)
                & col("format").eq("typst")
                & col("is_active").eq(true),
        )
        .order_by(col("version").desc())
        .first()
        .await?;
    let active_typst_source = active_typst_row
        .as_ref()
        .and_then(|r| String::from_utf8(r.content_bytes.clone()).ok())
        .unwrap_or_else(|| STARTER_D2P_TYPST.to_string());
    let active_typst_filename = active_typst_row
        .map(|r| r.filename)
        .unwrap_or_else(|| format!("{}.typ", doc.slug));

    let flash_ok: Option<String> = session.get("flash_ok");
    let flash_error: Option<String> = session.get("flash_error");

    Ok(view(
        "admin.doc_type_edit",
        data! {
            active_nav => "doc_types",
            doc,
            schema_yaml,
            templates,
            active_typst_source,
            active_typst_filename,
            flash_ok,
            flash_error,
        },
    ))
}

pub async fn doc_types_update(
    Params(id): Params<i64>,
    session: Session,
    request: Request,
) -> laravel::Result<Redirect> {
    let form = request.parse::<UpdateDocTypeInput>()?;
    let schema = match DocSchema::from_json_or_yaml(&form.schema_text) {
        Ok(s) => s,
        Err(e) => {
            session.flash("flash_error", format!("Schema tidak valid: {e}"));
            return Ok(Redirect::to(format!("/admin/doc-types/{id}")));
        }
    };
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

    session.flash("flash_ok", "Perubahan dokumen & schema berhasil disimpan.");
    Ok(Redirect::to(format!("/admin/doc-types/{id}")))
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
        session.flash("flash_ok", "Status tipe dokumen diperbarui.");
    }
    Ok(Redirect::to("/admin/doc-types"))
}

pub async fn doc_types_delete(
    Params(id): Params<i64>,
    session: Session,
) -> laravel::Result<Redirect> {
    db::table("doc_types").filter(col("id").eq(id)).delete().await?;
    session.flash("flash_ok", "Tipe dokumen dihapus.");
    Ok(Redirect::to("/admin/doc-types"))
}

// ==================== TEMPLATES ====================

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
        session.flash("flash_error", "File template harus berekstensi .typ atau .docx");
        return Ok(Redirect::to(format!("/admin/doc-types/{doc_type_id}")));
    };

    let bytes = form.template_file.bytes().await?;
    if bytes.is_empty() {
        session.flash("flash_error", "File template kosong.");
        return Ok(Redirect::to(format!("/admin/doc-types/{doc_type_id}")));
    }

    let label = label_from_filename(&filename);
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
        format!("Template '{filename}' (v{version}) berhasil diunggah dan diaktifkan."),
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
        session.flash("flash_error", "Isi template Typst tidak boleh kosong.");
        return Ok(Redirect::to(format!("/admin/doc-types/{doc_type_id}")));
    }

    let raw_name = form
        .filename
        .as_deref()
        .unwrap_or("template.typ")
        .trim();
    let filename = if raw_name.is_empty() {
        "template.typ".to_string()
    } else if raw_name.to_ascii_lowercase().ends_with(".typ") {
        raw_name.to_string()
    } else {
        format!("{raw_name}.typ")
    };

    let label = label_from_filename(&filename);
    let (_, version) =
        save_new_template(doc_type_id, &filename, "typst", &label, source.as_bytes().to_vec())
            .await
            .map_err(|e| laravel::Error::msg(e.to_string()))?;

    session.flash(
        "flash_ok",
        format!("Template Typst '{filename}' (v{version}) berhasil disimpan & diaktifkan."),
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
    session.flash("flash_ok", format!("Template '{}' dihapus.", row.filename));
    Ok(Redirect::to(format!("/admin/doc-types/{}", row.doc_type_id)))
}

pub async fn templates_activate(
    Params(template_id): Params<i64>,
    session: Session,
) -> laravel::Result<Redirect> {
    let row: TemplateDownloadRow = db::table("doc_templates")
        .select(["filename", "format", "doc_type_id", "content_bytes"])
        .find_or_fail(template_id)
        .await?;
    let now = laravel::now();
    db::table("doc_templates")
        .filter(
            col("doc_type_id").eq(row.doc_type_id)
                & col("format").eq(&row.format),
        )
        .update(values! { is_active: false, updated_at: now.clone() })
        .await?;
    db::table("doc_templates")
        .filter(col("id").eq(template_id))
        .update(values! { is_active: true, updated_at: now })
        .await?;
    session.flash(
        "flash_ok",
        format!("Template '{}' diaktifkan.", row.filename),
    );
    Ok(Redirect::to(format!("/admin/doc-types/{}", row.doc_type_id)))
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
    let discord_id = form.discord_user_id.trim();
    if discord_id.is_empty() || !discord_id.chars().all(|c| c.is_ascii_digit()) {
        session.flash("flash_error", "Discord User ID harus berupa angka (snowflake).");
        return Ok(Redirect::to("/admin/users"));
    }
    let role = if form.role == "admin" { "admin" } else { "user" };
    let now = laravel::now();

    let exists = db::table("discord_users")
        .filter(col("discord_user_id").eq(discord_id))
        .exists()
        .await?;
    if exists {
        db::table("discord_users")
            .filter(col("discord_user_id").eq(discord_id))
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
                discord_user_id: discord_id,
                username: Option::<String>::None,
                full_name: form.full_name,
                role: role,
                is_allowed: true,
                created_at: now.clone(),
                updated_at: now,
            })
            .await?;
    }
    session.flash("flash_ok", "User whitelist berhasil disimpan.");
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
        session.flash("flash_ok", "Status akses user diperbarui.");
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
    session.flash("flash_ok", "Role user diperbarui.");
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
    session.flash("flash_ok", "Nama pembuat dokumen (whitelist) diperbarui.");
    Ok(Redirect::to("/admin/users"))
}

pub async fn users_delete(Params(id): Params<i64>, session: Session) -> laravel::Result<Redirect> {
    db::table("discord_users").filter(col("id").eq(id)).delete().await?;
    session.flash("flash_ok", "User dihapus dari whitelist.");
    Ok(Redirect::to("/admin/users"))
}

// ==================== LOGS ====================

pub async fn logs_index() -> laravel::Result<View> {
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
        ])
        .order_by(col("id").desc())
        .limit(100)
        .get()
        .await?;
    let logs = enrich_logs(rows).await?;

    Ok(view(
        "admin.logs",
        data! {
            active_nav => "logs",
            logs,
        },
    ))
}
