use std::collections::BTreeMap;
use std::future::Future;
use std::time::Instant;

use chrono::Utc;
use futures_util::StreamExt;
use laravel::Result;
use laravel::db::{self, col, values};
use serde::{Deserialize, Serialize};

use crate::domain::lang::{self, tr};
use crate::domain::clock::wib_timestamp;
use crate::domain::schema::{DocSchema, FilenameVars, OutputFormat};
use crate::services::catalog;
use crate::services::docx_gen::render_docx;
use crate::services::image_proc::process_image;
use crate::services::render_limit;
use crate::services::stored_file::StoredFile;
use crate::services::typst_gen::{
    CreatorInfo, DocumentRenderContext, RenderFieldItem, RenderPhotoItem, RenderSectionItem,
    render_typst_pdf,
};

fn lerr(e: impl std::fmt::Display) -> laravel::Error {
    laravel::Error::msg(e.to_string())
}

#[derive(Debug, Clone, db::FromRow)]
pub struct DocTypeRow {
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

#[derive(Debug, Clone, db::FromRow)]
pub struct DocTemplateRow {
    pub id: i64,
    pub doc_type_id: i64,
    pub version: i32,
    pub filename: String,
    pub format: String,
    pub content_bytes: Vec<u8>,
    pub is_active: bool,
    pub label: Option<String>,
}

#[derive(Debug, Clone, db::FromRow)]
pub struct DocSessionRow {
    pub id: i64,
    pub discord_user_id: String,
    pub doc_type_id: i64,
    pub status: String,
    pub current_step_key: Option<String>,
    pub fields_data: String,
    pub template_id: Option<i64>,
}

#[derive(Debug, Clone, db::FromRow)]
pub struct SessionPhotoRow {
    pub id: i64,
    pub session_id: i64,
    pub section_key: Option<String>,
    pub attachment_url: String,
    pub attachment_id: Option<String>,
    pub channel_id: Option<String>,
    pub message_id: Option<String>,
    pub caption: Option<String>,
    pub sort_order: i32,
}

/// See its use in [`generate_document_for_session`].
static PHOTO_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// Photos downloaded ahead at the same time, by all jobs together. Each is held in memory (at most
/// 20–25 MB) until it was processed.
const DOWNLOADS: usize = 4;
static DOWNLOAD_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(DOWNLOADS);

/// A downloaded photo waiting to be processed.
struct RawPhoto {
    bytes: Vec<u8>,
    download_ms: i64,
    _slot: tokio::sync::SemaphorePermit<'static>,
}

/// Downloads the photos of a draft from the platform they were sent on.
pub trait PhotoSource: Sync {
    fn fetch(&self, photo: &SessionPhotoRow) -> impl Future<Output = Result<Vec<u8>>> + Send;
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PhotoTiming {
    pub index: usize,
    pub download_ms: i64,
    pub process_ms: i64,
    pub raw_kb: i64,
    pub out_kb: i64,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GenerationMetrics {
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
    #[serde(default)]
    pub photos: Vec<PhotoTiming>,
}

impl GenerationMetrics {
    pub fn recompute_bottleneck(&mut self) {
        let stages = [
            ("download", self.download_ms),
            ("process", self.process_ms),
            ("render", self.render_ms),
            ("upload", self.upload_ms),
        ];
        let (name, ms) = stages
            .into_iter()
            .max_by_key(|(_, v)| *v)
            .unwrap_or(("unknown", 0));
        self.bottleneck = if ms > 0 {
            name.to_string()
        } else {
            "none".to_string()
        };
    }

    pub fn short_summary(&self) -> String {
        let mut parts = vec![
            format!("dl {}ms", self.download_ms),
            format!("img {}ms", self.process_ms),
            format!("render {}ms", self.render_ms),
        ];
        if self.upload_ms > 0 {
            parts.push(format!("send {}ms", self.upload_ms));
        }
        parts.join(" • ")
    }
}

/// What the log says about a document besides its [`GenerationMetrics`]; see [`log_generation`].
pub struct GenerationLog {
    session_id: i64,
    user_key: String,
    doc_type_slug: String,
    output_format: &'static str,
}

pub struct GeneratedDocument {
    pub log: GenerationLog,
    /// Template the document was rendered with.
    pub template_id: i64,
    pub filename: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub photo_count: usize,
    pub duration_ms: i64,
    pub metrics: GenerationMetrics,
}

fn to_kb(bytes: usize) -> i64 {
    ((bytes as f64) / 1024.0).round() as i64
}

async fn download_photo(
    source: &impl PhotoSource,
    idx: usize,
    row: &SessionPhotoRow,
) -> Result<RawPhoto> {
    // Slots go out in order, so the photo a job waits for always gets one first.
    let slot = DOWNLOAD_SLOTS.acquire().await.map_err(lerr)?;
    let t_dl = Instant::now();
    let bytes = source
        .fetch(row)
        .await
        .map_err(|e| lerr(tr!("Could not download photo #{}: {e}", "Gagal mengunduh foto #{}: {e}", idx + 1)))?;
    Ok(RawPhoto {
        bytes,
        download_ms: t_dl.elapsed().as_millis() as i64,
        _slot: slot,
    })
}

/// Fetch active photos from Discord CDN on demand (refreshing expired signed URLs if needed),
/// compress them, render the active template (`.typ` PDF or `.docx` Word), and log exact
/// per-stage timings (`db_load_ms`, `download_ms`, `process_ms`, `render_ms`).
/// Call [`record_upload_timing`] after sending the file to Discord to complete `upload_ms` & `total_ms`.
pub async fn generate_document_for_session(
    source: &impl PhotoSource,
    session: &DocSessionRow,
    doc_type: &DocTypeRow,
    schema: &DocSchema,
    creator: &CreatorInfo,
) -> Result<GeneratedDocument> {
    let started = Instant::now();
    let format = OutputFormat::from_str_loose(&doc_type.output_format);
    let tpl_format = format.template_format();

    let mut metrics = GenerationMetrics::default();

    // 1. DB Load (template + photo metadata)
    let t_db = Instant::now();
    // The session's chosen template (even if deactivated since), else the newest active one.
    let template = catalog::template_for_session(doc_type.id, tpl_format, session.template_id);
    let photo_rows = async {
        db::table("session_photos")
            .filter(col("session_id").eq(session.id))
            .order_by(col("sort_order").asc())
            .order_by(col("id").asc())
            .get::<SessionPhotoRow>()
            .await
    };
    let (template, photo_rows) = tokio::try_join!(template, photo_rows)?;
    let template: DocTemplateRow = template.ok_or_else(|| {
        laravel::Error::msg(tr!("There is no active template ({}) for document '{}'. Upload one in the web admin or with /admin_upload_template {}", "Template aktif ({}) untuk dokumen '{}' belum diunggah. Upload lewat Web Admin atau /admin_upload_template {}",
            tpl_format, doc_type.name, doc_type.slug
        ))
    })?;
    let template_id = template.id;
    metrics.db_load_ms = t_db.elapsed().as_millis() as i64;

    tracing::info!(
        session_id = session.id,
        doc = %doc_type.slug,
        format = %format.as_str(),
        photos = photo_rows.len(),
        db_load_ms = metrics.db_load_ms,
        template = %template.filename,
        "Starting document generation pipeline"
    );

    let mut fields: BTreeMap<String, String> =
        serde_json::from_str(&session.fields_data).unwrap_or_default();
    for f in &schema.fields {
        fields.entry(f.key.clone()).or_default();
    }

    let field_list: Vec<RenderFieldItem> = schema
        .fields
        .iter()
        .map(|f| RenderFieldItem {
            key: f.key.clone(),
            label: f.label.clone(),
            value: fields.get(&f.key).cloned().unwrap_or_default(),
        })
        .collect();

    // 2. Download, several photos at a time, while 3. Image Process does them one by one in order.
    let t_photos = Instant::now();
    let (ready, mut downloaded) = tokio::sync::mpsc::channel::<RawPhoto>(DOWNLOADS);
    let downloads: Vec<_> = photo_rows
        .iter()
        .enumerate()
        .map(|(idx, row)| download_photo(source, idx, row))
        .collect();
    let download_all = async {
        let mut downloads = futures_util::stream::iter(downloads).buffered(DOWNLOADS);
        while let Some(photo) = downloads.next().await {
            // Only fails when processing has stopped with an error of its own.
            if ready.send(photo?).await.is_err() {
                break;
            }
        }
        drop(ready);
        Ok::<_, laravel::Error>(())
    };
    let mut rendered_photos: Vec<RenderPhotoItem> = Vec::with_capacity(photo_rows.len());
    let process_all = async {
        for (idx, row) in photo_rows.iter().enumerate() {
            // Closed early means a download failed, which `download_all` reports.
            let Some(photo) = downloaded.recv().await else {
                break;
            };
            let dl_ms = photo.download_ms;
            let raw_kb = to_kb(photo.bytes.len());
            metrics.raw_total_kb += raw_kb;

            let t_proc = Instant::now();
            let (max_width, quality) = (
                schema.image_rules.max_width_px,
                schema.image_rules.jpeg_quality,
            );
            // Decoding is the hungriest step, so all jobs together do one photo at a time. The permit
            // goes along: the photo keeps its memory even if this job is dropped meanwhile.
            let permit = PHOTO_SLOT.acquire().await.map_err(lerr)?;
            let lang = lang::current();
            let processed = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                lang::sync_scope(lang, || process_image(&photo.bytes, max_width, quality))
            })
            .await
            .map_err(lerr)?
            .map_err(|e| lerr(tr!("Could not process photo #{}: {e}", "Gagal memproses foto #{}: {e}", idx + 1)))?;
            let proc_ms = t_proc.elapsed().as_millis() as i64;
            let out_kb = to_kb(processed.jpeg_bytes.len());
            metrics.process_ms += proc_ms;
            metrics.processed_total_kb += out_kb;

            tracing::info!(
                session_id = session.id,
                photo = idx + 1,
                download_ms = dl_ms,
                raw_kb,
                process_ms = proc_ms,
                out_kb,
                dims = %format!("{}x{}", processed.width, processed.height),
                "Processed photo"
            );

            metrics.photos.push(PhotoTiming {
                index: idx + 1,
                download_ms: dl_ms,
                process_ms: proc_ms,
                raw_kb,
                out_kb,
                width: processed.width,
                height: processed.height,
            });

            let section_label = row
                .section_key
                .as_deref()
                .and_then(|k| schema.find_section(k))
                .map(|s| s.label.clone())
                .unwrap_or_else(|| "Lampiran".into());

            rendered_photos.push(RenderPhotoItem {
                index: idx + 1,
                section_key: row.section_key.clone(),
                section_label,
                caption: row.caption.clone().unwrap_or_default(),
                image: processed,
            });
        }
        Ok::<_, laravel::Error>(())
    };
    tokio::try_join!(download_all, process_all)?;
    // Downloads overlap with each other and with processing. What counts is the time they add, so
    // that the stages sum up to the total.
    metrics.download_ms = (t_photos.elapsed().as_millis() as i64 - metrics.process_ms).max(0);

    let mut sections: Vec<RenderSectionItem> = Vec::new();
    for sec in &schema.photo_sections {
        let indices: Vec<usize> = rendered_photos
            .iter()
            .enumerate()
            .filter(|(_, p)| p.section_key.as_deref() == Some(sec.key.as_str()))
            .map(|(i, _)| i)
            .collect();
        if !indices.is_empty() {
            sections.push(RenderSectionItem {
                key: sec.key.clone(),
                label: sec.label.clone(),
                photo_indices: indices,
            });
        }
    }
    if !sections.is_empty() {
        let uncat: Vec<usize> = rendered_photos
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.section_key
                    .as_deref()
                    .and_then(|k| schema.find_section(k))
                    .is_none()
            })
            .map(|(i, _)| i)
            .collect();
        if !uncat.is_empty() {
            sections.push(RenderSectionItem {
                key: "other".into(),
                label: "Lampiran Lainnya".into(),
                photo_indices: uncat,
            });
        }
    }

    let ts = wib_timestamp(Utc::now());
    let ctx = DocumentRenderContext {
        doc_name: doc_type.name.clone(),
        doc_slug: doc_type.slug.clone(),
        generated_at: ts.display(),
        generated_date: ts.date_display.clone(),
        generated_time: ts.time_display.clone(),
        generated_by: creator.display_name.clone(),
        creator: creator.clone(),
        fields: fields.clone(),
        field_list,
        photos: rendered_photos,
        sections,
    };

    let template_name = template
        .label
        .clone()
        .unwrap_or_else(|| template.filename.clone());

    // 4. Document render (PDF Typst or DOCX XML ZIP), in a render slot shared with admin previews.
    // Waiting for the slot and for the render are both time-limited (see `render_limit`).
    // `render_ms` is measured inside the slot, so a queue does not look like a slow template.
    let (doc_bytes, render_time) = match format {
        OutputFormat::Pdf => {
            let tpl_str = String::from_utf8(template.content_bytes)
                .map_err(|e| lerr(tr!("The Typst template (.typ) is not valid UTF-8 text: {e}", "Template Typst (.typ) bukan teks UTF-8 valid: {e}")))?;
            render_limit::run_render(&doc_type.slug, template_id, move || {
                let started = Instant::now();
                Ok((render_typst_pdf(&tpl_str, &ctx)?, started.elapsed()))
            })
            .await
        }
        OutputFormat::Docx => {
            let tpl_bytes = template.content_bytes;
            render_limit::run_render(&doc_type.slug, template_id, move || {
                let started = Instant::now();
                Ok((render_docx(&tpl_bytes, &ctx)?, started.elapsed()))
            })
            .await
        }
    }
    .map_err(lerr)?;
    metrics.render_ms = render_time.as_millis() as i64;
    metrics.output_kb = to_kb(doc_bytes.len());
    metrics.total_ms = started.elapsed().as_millis() as i64;
    metrics.recompute_bottleneck();

    let mut filename_fields = fields.clone();
    filename_fields
        .entry("generated_by".into())
        .or_insert_with(|| creator.display_name.clone());
    filename_fields
        .entry("author".into())
        .or_insert_with(|| creator.display_name.clone());
    filename_fields
        .entry("discord_id".into())
        .or_insert_with(|| creator.discord_id.clone());
    filename_fields
        .entry("username".into())
        .or_insert_with(|| creator.username.clone());
    let filename_vars = FilenameVars {
        slug: &doc_type.slug,
        versi: doc_type.version,
        template: &template_name,
        ts: &ts,
        pembuat: &creator.display_name,
        username: &creator.username,
    };
    let filename = schema.render_filename(&filename_vars, &filename_fields, format.extension());

    tracing::info!(
        session_id = session.id,
        doc = %doc_type.slug,
        format = %format.as_str(),
        filename = %filename,
        db_load_ms = metrics.db_load_ms,
        download_ms = metrics.download_ms,
        raw_kb = metrics.raw_total_kb,
        process_ms = metrics.process_ms,
        processed_kb = metrics.processed_total_kb,
        render_ms = metrics.render_ms,
        output_kb = metrics.output_kb,
        pre_send_total_ms = metrics.total_ms,
        bottleneck = %metrics.bottleneck,
        "Document rendered successfully (awaiting Discord upload)"
    );

    Ok(GeneratedDocument {
        log: GenerationLog {
            session_id: session.id,
            user_key: session.discord_user_id.clone(),
            doc_type_slug: doc_type.slug.clone(),
            output_format: format.as_str(),
        },
        template_id,
        filename,
        mime_type: format.mime_type().to_string(),
        bytes: doc_bytes,
        photo_count: photo_rows.len(),
        duration_ms: metrics.total_ms,
        metrics,
    })
}

/// Writes the log row of a generated document and returns its id. It says "success" from here on;
/// [`record_upload_timing`] corrects that when the document can't be delivered.
pub async fn log_generation(log: &GenerationLog, metrics: &GenerationMetrics) -> Option<i64> {
    let now = laravel::now();
    db::table("generation_logs")
        .insert_get_id(
            values! {
                session_id: log.session_id,
                discord_user_id: log.user_key.clone(),
                doc_type_slug: log.doc_type_slug.clone(),
                output_format: log.output_format,
                photo_count: metrics.photos.len() as i32,
                duration_ms: metrics.total_ms,
                status: "success",
                error_message: Option::<String>::None,
                metrics_json: serde_json::to_string(metrics).ok(),
                created_at: now.clone(),
                updated_at: now,
            },
            "id",
        )
        .await
        .inspect_err(|err| tracing::warn!(error = %err, "Saving the generation log failed"))
        .ok()
}

/// Update the generation log row with Discord upload duration (`upload_ms`), final `total_ms`,
/// recalculated bottleneck stage, and where the sent file is (`file`, when known).
pub async fn record_upload_timing(
    log_id: Option<i64>,
    mut metrics: GenerationMetrics,
    upload_ms: i64,
    filename: &str,
    sent: std::result::Result<Option<StoredFile>, String>,
) {
    metrics.upload_ms = upload_ms;
    metrics.total_ms = metrics.db_load_ms
        + metrics.download_ms
        + metrics.process_ms
        + metrics.render_ms
        + upload_ms;
    metrics.recompute_bottleneck();

    tracing::info!(
        log_id = ?log_id,
        filename = %filename,
        db_load_ms = metrics.db_load_ms,
        download_ms = metrics.download_ms,
        process_ms = metrics.process_ms,
        render_ms = metrics.render_ms,
        upload_ms = metrics.upload_ms,
        total_ms = metrics.total_ms,
        output_kb = metrics.output_kb,
        bottleneck = %metrics.bottleneck,
        sent = sent.is_ok(),
        "Document pipeline complete"
    );

    let Some(id) = log_id else {
        return;
    };
    let mut changes = values! {
        duration_ms: metrics.total_ms,
        metrics_json: serde_json::to_string(&metrics).ok(),
        updated_at: laravel::now(),
    };
    match sent {
        Ok(Some(file)) => {
            changes = changes
                .set("filename", file.filename)
                .set("file_size", file.size)
                .set("file_platform", file.platform)
                .set("file_ref", file.file_ref.to_string());
        }
        Ok(None) => {}
        // The row was written as a success before the upload, but nobody got the file.
        Err(err) => changes = changes.set("status", "error").set("error_message", err),
    }
    let saved = db::table("generation_logs")
        .filter(col("id").eq(id))
        .update(changes)
        .await;
    if let Err(err) = saved {
        tracing::warn!(error = %err, log_id = id, "Updating the generation log failed");
    }
}

pub async fn log_generation_error(
    session_id: i64,
    discord_user_id: &str,
    doc_type_slug: &str,
    output_format: &str,
    err_msg: &str,
) {
    let now = laravel::now();
    let _ = db::table("generation_logs")
        .insert(values! {
            session_id: session_id,
            discord_user_id: discord_user_id,
            doc_type_slug: doc_type_slug,
            output_format: output_format,
            photo_count: 0,
            duration_ms: 0i64,
            status: "error",
            error_message: err_msg,
            metrics_json: Option::<String>::None,
            created_at: now.clone(),
            updated_at: now,
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_bottleneck_and_short_summary() {
        let mut m = GenerationMetrics {
            db_load_ms: 12,
            download_ms: 3400,
            process_ms: 420,
            render_ms: 780,
            upload_ms: 610,
            total_ms: 5222,
            ..Default::default()
        };
        m.recompute_bottleneck();
        assert_eq!(m.bottleneck, "download");
        assert_eq!(
            m.short_summary(),
            "dl 3400ms • img 420ms • render 780ms • send 610ms"
        );
    }
}
