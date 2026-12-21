//! Preview dokumen dari Web Admin: render PDF/DOCX contoh dengan data contoh dan foto buatan di
//! memori, tanpa menulis tabel apa pun.

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::Utc;
use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::domain::clock::{DocTimestamp, wib_timestamp};
use crate::domain::schema::{DocSchema, FilenameVars, OutputFormat};
use crate::services::doc_service::DocTypeRow;
use crate::services::docx_gen::render_docx;
use crate::services::image_proc::ProcessedImage;
use crate::services::typst_gen::{
    CreatorInfo, DocumentRenderContext, RenderFieldItem, RenderPhotoItem, RenderSectionItem,
    render_typst_pdf,
};

/// Hanya satu preview dirender sekaligus (RAM server 512 MB). Permit dipindah ke thread render,
/// jadi baru lepas saat render benar-benar selesai, juga kalau browser sudah berhenti menunggu.
static PREVIEW_LOCK: Semaphore = Semaphore::const_new(1);

/// Paling lama browser menunggu satu preview.
pub const PREVIEW_TIMEOUT: Duration = Duration::from_secs(20);
/// Jumlah foto contoh paling banyak.
pub const MAX_PREVIEW_PHOTOS: usize = 6;
/// Jumlah foto contoh kalau tidak dipilih.
pub const DEFAULT_PREVIEW_PHOTOS: usize = 3;
/// Batas ukuran `schema_text` dan `template_source`, dalam byte.
pub const MAX_PREVIEW_TEXT_BYTES: usize = 200 * 1024;

pub const BUSY_MESSAGE: &str = "Preview lain sedang dibuat, coba lagi sebentar.";
pub const TIMEOUT_MESSAGE: &str =
    "Preview terlalu lama (lebih dari 20 detik). Kurangi foto contoh atau sederhanakan template.";

/// Panjang pesan error template paling panjang yang dikirim ke browser, dalam karakter.
const MAX_ERROR_CHARS: usize = 1000;
/// Baris pesan error template paling banyak.
const MAX_ERROR_LINES: usize = 12;

const SAMPLE_CREATOR_NAME: &str = "Nama Pembuat";
const SAMPLE_CREATOR_USERNAME: &str = "username";
const SAMPLE_CREATOR_ROLE: &str = "admin";
const SAMPLE_CREATOR_ID: &str = "000000000000000000";

const PHOTO_WIDTH: u32 = 800;
const PHOTO_HEIGHT: u32 = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewError {
    /// Preview lain sedang dirender.
    Busy,
    /// Render melewati [`PREVIEW_TIMEOUT`].
    Timeout,
    /// Template gagal dirender; pesannya sudah dipotong.
    Template(String),
    /// Masukan tidak valid.
    Invalid(String),
}

impl PreviewError {
    pub fn message(&self) -> String {
        match self {
            Self::Busy => BUSY_MESSAGE.to_string(),
            Self::Timeout => TIMEOUT_MESSAGE.to_string(),
            Self::Template(m) | Self::Invalid(m) => m.clone(),
        }
    }
}

/// Template yang dirender: source Typst atau isi file Word.
#[derive(Debug, Clone)]
pub enum PreviewTemplate {
    Typst(String),
    Docx(Vec<u8>),
}

impl PreviewTemplate {
    pub fn output_format(&self) -> OutputFormat {
        match self {
            Self::Typst(_) => OutputFormat::Pdf,
            Self::Docx(_) => OutputFormat::Docx,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PreviewRequest {
    pub doc_type: DocTypeRow,
    pub schema: DocSchema,
    /// Label template untuk placeholder `{template}` nama file.
    pub template_label: String,
    pub template: PreviewTemplate,
    /// Jumlah foto contoh, 1 sampai [`MAX_PREVIEW_PHOTOS`].
    pub photos: usize,
}

/// Jumlah foto contoh per bagian: tiap bagian mendapat `min_photos`-nya selama foto masih ada,
/// sisanya masuk bagian pertama.
fn photos_per_section(count: usize, schema: &DocSchema) -> Vec<usize> {
    let mut left = count;
    let mut counts: Vec<usize> = schema
        .photo_sections
        .iter()
        .map(|s| {
            let n = s.min_photos.min(left);
            left -= n;
            n
        })
        .collect();
    if let Some(first) = counts.first_mut() {
        *first += left;
    }
    counts
}

/// Foto contoh: JPEG abu-abu 800×500 bernomor besar, dibuat di memori, urut per bagian foto.
/// Tanpa bagian foto, foto tidak punya bagian (label "Lampiran", seperti alur bot).
pub fn sample_photos(count: usize, schema: &DocSchema) -> Vec<RenderPhotoItem> {
    let sections: Vec<(Option<String>, String)> = if schema.photo_sections.is_empty() {
        vec![(None, "Lampiran".to_string())]
    } else {
        schema
            .photo_sections
            .iter()
            .map(|s| (Some(s.key.clone()), s.label.clone()))
            .collect()
    };
    let counts = if schema.photo_sections.is_empty() {
        vec![count]
    } else {
        photos_per_section(count, schema)
    };

    let mut photos = Vec::with_capacity(count);
    for ((key, label), n) in sections.into_iter().zip(counts) {
        for _ in 0..n {
            let index = photos.len() + 1;
            photos.push(RenderPhotoItem {
                index,
                section_key: key.clone(),
                section_label: label.clone(),
                caption: format!("Foto contoh {index}"),
                image: numbered_photo(index),
            });
        }
    }
    photos
}

/// Digit 5×7 piksel, baris dari atas, bit paling kiri = kolom pertama.
const DIGITS: [[u8; 7]; 10] = [
    [
        0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
    ],
    [
        0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
    ],
    [
        0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
    ],
    [
        0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
    ],
    [
        0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
    ],
    [
        0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
    ],
    [
        0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
    ],
    [
        0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
    ],
    [
        0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
    ],
    [
        0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
    ],
];

fn fill_rect(img: &mut RgbImage, x0: u32, y0: u32, w: u32, h: u32, color: Rgb<u8>) {
    for y in y0..(y0 + h).min(img.height()) {
        for x in x0..(x0 + w).min(img.width()) {
            img.put_pixel(x, y, color);
        }
    }
}

/// Satu foto contoh abu-abu dengan nomor `n` besar di tengah.
fn numbered_photo(n: usize) -> ProcessedImage {
    let (w, h) = (PHOTO_WIDTH, PHOTO_HEIGHT);
    let mut img = RgbImage::from_pixel(w, h, Rgb([194, 195, 199]));
    let frame = Rgb([95, 87, 79]);
    fill_rect(&mut img, 0, 0, w, 12, frame);
    fill_rect(&mut img, 0, h - 12, w, 12, frame);
    fill_rect(&mut img, 0, 0, 12, h, frame);
    fill_rect(&mut img, w - 12, 0, 12, h, frame);

    let digits: Vec<usize> = n
        .to_string()
        .bytes()
        .map(|b| usize::from(b - b'0'))
        .collect();
    let cell = 40u32;
    let glyph_w = 5 * cell;
    let gap = cell;
    let count = digits.len() as u32;
    let total_w = count * glyph_w + count.saturating_sub(1) * gap;
    let scale_w = total_w.min(w - 80);
    // Nomor lebih dari 3 digit tidak muat dengan sel 40 px; kecilkan selnya.
    let cell = if scale_w < total_w {
        (cell * scale_w / total_w).max(4)
    } else {
        cell
    };
    let glyph_w = 5 * cell;
    let gap = cell;
    let total_w = count * glyph_w + count.saturating_sub(1) * gap;
    let x0 = (w - total_w) / 2;
    let y0 = (h - 7 * cell) / 2;
    let ink = Rgb([40, 40, 46]);
    for (i, d) in digits.iter().enumerate() {
        let gx = x0 + i as u32 * (glyph_w + gap);
        for (row, bits) in DIGITS[*d].iter().enumerate() {
            for col in 0..5u32 {
                if bits & (0b10000 >> col) != 0 {
                    fill_rect(
                        &mut img,
                        gx + col * cell,
                        y0 + row as u32 * cell,
                        cell,
                        cell,
                        ink,
                    );
                }
            }
        }
    }

    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 80)
        .encode_image(&img)
        .expect("JPEG dari gambar di memori selalu bisa dibuat");
    ProcessedImage {
        jpeg_bytes: jpeg,
        width: w,
        height: h,
    }
}

fn sample_creator() -> CreatorInfo {
    CreatorInfo {
        discord_id: SAMPLE_CREATOR_ID.to_string(),
        display_name: SAMPLE_CREATOR_NAME.to_string(),
        username: SAMPLE_CREATOR_USERNAME.to_string(),
        role: SAMPLE_CREATOR_ROLE.to_string(),
    }
}

/// Konteks contoh: pembuat "Nama Pembuat", waktu `ts`, setiap isian berisi `Contoh <label>`.
pub fn sample_context(
    doc_type: &DocTypeRow,
    schema: &DocSchema,
    photos: Vec<RenderPhotoItem>,
    ts: &DocTimestamp,
) -> DocumentRenderContext {
    let field_list: Vec<RenderFieldItem> = schema
        .fields
        .iter()
        .map(|f| RenderFieldItem {
            key: f.key.clone(),
            label: f.label.clone(),
            value: format!("Contoh {}", f.label),
        })
        .collect();
    let fields: BTreeMap<String, String> = field_list
        .iter()
        .map(|f| (f.key.clone(), f.value.clone()))
        .collect();

    let sections: Vec<RenderSectionItem> = schema
        .photo_sections
        .iter()
        .filter_map(|sec| {
            let indices: Vec<usize> = photos
                .iter()
                .enumerate()
                .filter(|(_, p)| p.section_key.as_deref() == Some(sec.key.as_str()))
                .map(|(i, _)| i)
                .collect();
            (!indices.is_empty()).then(|| RenderSectionItem {
                key: sec.key.clone(),
                label: sec.label.clone(),
                photo_indices: indices,
            })
        })
        .collect();

    let creator = sample_creator();
    DocumentRenderContext {
        doc_name: doc_type.name.clone(),
        doc_slug: doc_type.slug.clone(),
        generated_at: ts.display(),
        generated_date: ts.date_display.clone(),
        generated_time: ts.time_display.clone(),
        generated_by: creator.display_name.clone(),
        creator,
        fields,
        field_list,
        photos,
        sections,
    }
}

/// Nama file seperti alur bot: pola schema, isian contoh, dan placeholder pembuat lama.
fn preview_filename(
    request: &PreviewRequest,
    ctx: &DocumentRenderContext,
    ts: &DocTimestamp,
    format: OutputFormat,
) -> String {
    let mut fields = ctx.fields.clone();
    let creator = &ctx.creator;
    fields
        .entry("generated_by".into())
        .or_insert_with(|| creator.display_name.clone());
    fields
        .entry("author".into())
        .or_insert_with(|| creator.display_name.clone());
    fields
        .entry("discord_id".into())
        .or_insert_with(|| creator.discord_id.clone());
    fields
        .entry("username".into())
        .or_insert_with(|| creator.username.clone());
    let vars = FilenameVars {
        slug: &request.doc_type.slug,
        versi: request.doc_type.version,
        template: &request.template_label,
        ts,
        pembuat: &creator.display_name,
        username: &creator.username,
    };
    request
        .schema
        .render_filename(&vars, &fields, format.extension())
}

/// Pesan error template secukupnya: paling banyak [`MAX_ERROR_LINES`] baris dan
/// [`MAX_ERROR_CHARS`] karakter, diakhiri "…" kalau dipotong.
fn trim_error(message: &str) -> String {
    let message = message.trim();
    let mut out: String = message
        .lines()
        .take(MAX_ERROR_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    let mut cut = out.len() < message.len();
    if out.chars().count() > MAX_ERROR_CHARS {
        out = out.chars().take(MAX_ERROR_CHARS).collect();
        cut = true;
    }
    if cut {
        out = out.trim_end().to_string();
        out.push('…');
    }
    out
}

/// Render satu preview. Hanya satu berjalan sekaligus ([`PreviewError::Busy`]); yang lebih lama
/// dari [`PREVIEW_TIMEOUT`] menjadi [`PreviewError::Timeout`]. Tidak menyentuh database.
pub async fn render_preview(
    request: PreviewRequest,
) -> Result<(Vec<u8>, String, OutputFormat), PreviewError> {
    render_preview_within(request, PREVIEW_TIMEOUT).await
}

async fn render_preview_within(
    request: PreviewRequest,
    timeout: Duration,
) -> Result<(Vec<u8>, String, OutputFormat), PreviewError> {
    if !(1..=MAX_PREVIEW_PHOTOS).contains(&request.photos) {
        return Err(PreviewError::Invalid(format!(
            "Jumlah foto contoh harus 1 sampai {MAX_PREVIEW_PHOTOS}."
        )));
    }
    let permit = PREVIEW_LOCK.try_acquire().map_err(|_| PreviewError::Busy)?;
    let format = request.template.output_format();
    let ts = wib_timestamp(Utc::now());

    let render = tokio::task::spawn_blocking(move || {
        // Dilepas saat closure ini selesai, bukan saat browser berhenti menunggu: thread render
        // tidak bisa dihentikan, dan dua render sekaligus bisa menghabiskan RAM.
        let _permit = permit;
        let photos = sample_photos(request.photos, &request.schema);
        let ctx = sample_context(&request.doc_type, &request.schema, photos, &ts);
        let bytes = match &request.template {
            PreviewTemplate::Typst(source) => render_typst_pdf(source, &ctx),
            PreviewTemplate::Docx(bytes) => render_docx(bytes, &ctx),
        }
        .map_err(|e| e.to_string())?;
        Ok::<_, String>((bytes, preview_filename(&request, &ctx, &ts, format)))
    });

    match tokio::time::timeout(timeout, render).await {
        Err(_) => Err(PreviewError::Timeout),
        Ok(Err(join)) => Err(PreviewError::Template(trim_error(&format!(
            "Render preview berhenti tidak terduga: {join}"
        )))),
        Ok(Ok(Err(message))) => Err(PreviewError::Template(trim_error(&message))),
        Ok(Ok(Ok((bytes, filename)))) => Ok((bytes, filename, format)),
    }
}

/// Ambil kunci preview di luar [`render_preview`], untuk test "preview lain sedang dibuat".
#[doc(hidden)]
pub fn try_hold_lock() -> Option<SemaphorePermit<'static>> {
    PREVIEW_LOCK.try_acquire().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::schema::PhotoSectionDef;

    fn section(key: &str, min_photos: usize) -> PhotoSectionDef {
        PhotoSectionDef {
            key: key.into(),
            label: format!("Bagian {key}"),
            min_photos,
            description: None,
        }
    }

    #[test]
    fn sample_photos_follow_min_photos() {
        let schema = DocSchema {
            photo_sections: vec![section("a", 2), section("b", 1)],
            ..Default::default()
        };
        let photos = sample_photos(4, &schema);
        let keys: Vec<&str> = photos
            .iter()
            .map(|p| p.section_key.as_deref().unwrap_or(""))
            .collect();
        assert_eq!(keys, ["a", "a", "a", "b"]);
        assert_eq!(photos[3].section_label, "Bagian b");
        let indices: Vec<usize> = photos.iter().map(|p| p.index).collect();
        assert_eq!(indices, [1, 2, 3, 4]);
        for p in &photos {
            assert_eq!((p.image.width, p.image.height), (800, 500));
            let decoded = image::load_from_memory(&p.image.jpeg_bytes).expect("valid JPEG");
            assert_eq!((decoded.width(), decoded.height()), (800, 500));
        }
        // Fewer photos than the minimums: filled in section order.
        let few: Vec<Option<String>> = sample_photos(2, &schema)
            .into_iter()
            .map(|p| p.section_key)
            .collect();
        assert_eq!(few, [Some("a".to_string()), Some("a".to_string())]);
        // No sections: photos without a section.
        let none = sample_photos(3, &DocSchema::default());
        assert_eq!(none.len(), 3);
        assert!(none.iter().all(|p| p.section_key.is_none()));
    }

    fn doc_type() -> DocTypeRow {
        DocTypeRow {
            id: 1,
            slug: "d2p".into(),
            name: "D2P".into(),
            description: None,
            output_format: "pdf".into(),
            input_mode: "free".into(),
            schema_json: "{}".into(),
            is_active: true,
            family: Some("d2p".into()),
            version: 2,
        }
    }

    #[test]
    fn sample_context_fills_fields_and_creator() {
        let schema = DocSchema {
            fields: vec![crate::domain::schema::FieldDef {
                key: "lokasi".into(),
                label: "Lokasi kerja".into(),
                required: true,
                placeholder: None,
            }],
            photo_sections: vec![section("a", 1), section("kosong", 0)],
            ..Default::default()
        };
        let ts = wib_timestamp(Utc::now());
        let ctx = sample_context(&doc_type(), &schema, sample_photos(2, &schema), &ts);
        assert_eq!(ctx.fields["lokasi"], "Contoh Lokasi kerja");
        assert_eq!(ctx.field_list[0].value, "Contoh Lokasi kerja");
        assert_eq!(ctx.generated_by, "Nama Pembuat");
        assert_eq!(
            (ctx.creator.username.as_str(), ctx.creator.role.as_str()),
            ("username", "admin")
        );
        // Sections without photos are left out, as in the bot pipeline.
        assert_eq!(ctx.sections.len(), 1);
        assert_eq!(ctx.sections[0].photo_indices, [0, 1]);
    }

    #[test]
    fn trim_error_keeps_messages_short() {
        assert_eq!(trim_error("  error: x  "), "error: x");
        let long_lines: String = (0..40).map(|i| format!("baris {i}\n")).collect();
        let trimmed = trim_error(&long_lines);
        assert_eq!(trimmed.lines().count(), MAX_ERROR_LINES);
        assert!(trimmed.ends_with('…'), "{trimmed}");
        let wide = "é".repeat(5000);
        let trimmed = trim_error(&wide);
        assert_eq!(trimmed.chars().count(), MAX_ERROR_CHARS + 1);
    }

    fn request(source: &str, photos: usize) -> PreviewRequest {
        PreviewRequest {
            doc_type: doc_type(),
            schema: DocSchema::default(),
            template_label: "Standar".into(),
            template: PreviewTemplate::Typst(source.into()),
            photos,
        }
    }

    /// The only lib test that takes the global lock, so it cannot race another test.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lock_is_released_only_when_render_finishes() {
        // Slow enough to outlive a 1 ms wait, cheap on memory.
        let slow = "#let n = 0\n#for i in range(400000) { n += 1 }\n#n";
        let started = std::time::Instant::now();
        let result = render_preview_within(request(slow, 1), Duration::from_millis(1)).await;
        assert_eq!(result, Err(PreviewError::Timeout));
        // The render thread still holds the lock after the browser stopped waiting.
        assert!(
            try_hold_lock().is_none(),
            "lock released before the render finished"
        );
        let mut permit = None;
        while permit.is_none() {
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "render never finished"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
            permit = try_hold_lock();
        }
        drop(permit);

        // A failed render gives the lock back too, with Typst's message.
        let err = render_preview(request("#tidak_ada()", 1))
            .await
            .unwrap_err();
        match &err {
            PreviewError::Template(m) => assert!(m.contains("tidak_ada"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert!(try_hold_lock().is_some());

        // Out-of-range photo counts never take the lock.
        assert!(matches!(
            render_preview(request("x", 0)).await,
            Err(PreviewError::Invalid(_))
        ));
        let (pdf, name, format) = render_preview(request("Halo", 6)).await.unwrap();
        assert!(pdf.starts_with(b"%PDF"));
        assert!(name.starts_with("d2p-") && name.ends_with(".pdf"), "{name}");
        assert_eq!(format, OutputFormat::Pdf);
    }
}
