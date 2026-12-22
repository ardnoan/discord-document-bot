//! Preview dokumen dari Web Admin: render PDF/DOCX contoh dengan data contoh dan foto buatan di
//! memori, tanpa menulis tabel apa pun. Render berjalan di proses anak (`preview:render`) yang
//! bisa dibunuh dan, di Linux, dibatasi memori dan waktu CPU-nya.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::domain::lang::{self, Lang, Text, pick, tr};
use crate::domain::clock::{DocTimestamp, wib_timestamp};
use crate::domain::schema::{DocSchema, FilenameVars, OutputFormat};
use crate::services::doc_service::DocTypeRow;
use crate::services::docx_gen::render_docx;
use crate::services::image_proc::ProcessedImage;
use crate::services::render_limit::{self, RenderSlot};
use crate::services::typst_gen::{
    CreatorInfo, DocumentRenderContext, RenderFieldItem, RenderPhotoItem, RenderSectionItem,
    render_typst_pdf,
};

/// Hanya satu preview dirender sekaligus (RAM server 512 MB). Kunci ini, bersama satu slot
/// render bersama ([`render_limit`]), baru lepas saat proses anak preview selesai atau sudah
/// dibunuh dan berhenti.
static PREVIEW_LOCK: Semaphore = Semaphore::const_new(1);

/// Paling lama browser menunggu satu preview.
pub const PREVIEW_TIMEOUT: Duration = Duration::from_secs(20);
/// Jumlah foto contoh paling banyak.
pub const MAX_PREVIEW_PHOTOS: usize = 6;
/// Jumlah foto contoh kalau tidak dipilih.
pub const DEFAULT_PREVIEW_PHOTOS: usize = 3;
/// Batas ukuran `schema_text` dan `template_source`, dalam byte.
pub const MAX_PREVIEW_TEXT_BYTES: usize = 200 * 1024;

pub const BUSY_MESSAGE: Text = Text {
    en: "Another preview is being made, try again in a moment.",
    id: "Preview lain sedang dibuat, coba lagi sebentar.",
};
pub const DRAINING_MESSAGE: Text = Text {
    en: "The previous preview is still finishing, try again in a moment.",
    id: "Preview sebelumnya masih diselesaikan, coba lagi sebentar.",
};
pub const RENDER_BUSY_MESSAGE: Text = Text {
    en: "The server is making another document, try again in a moment.",
    id: "Server sedang membuat dokumen lain, coba lagi sebentar.",
};
pub const TIMEOUT_MESSAGE: Text = Text {
    en: "The preview took too long (more than 20 seconds). Use fewer sample photos or simplify the template.",
    id: "Preview terlalu lama (lebih dari 20 detik). Kurangi foto contoh atau sederhanakan template.",
};
pub const HEAVY_MESSAGE: Text = Text {
    en: "The template is too heavy to render (memory/time limit).",
    id: "Template terlalu berat untuk dirender (batas memori/waktu).",
};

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
    /// Proses anak preview yang waktunya habis belum berhenti.
    Draining,
    /// Semua slot render bersama sedang dipakai (bot atau preview).
    RenderBusy,
    /// Render melewati [`PREVIEW_TIMEOUT`]; proses anaknya sudah dibunuh.
    Timeout,
    /// Proses anak mati tanpa hasil: kehabisan memori atau waktu CPU, atau crash.
    Heavy,
    /// Template gagal dirender; pesannya sudah dipotong.
    Template(String),
    /// Masukan tidak valid.
    Invalid(String),
}

impl PreviewError {
    pub fn message(&self) -> String {
        match self {
            Self::Busy => BUSY_MESSAGE.to_string(),
            Self::Draining => DRAINING_MESSAGE.to_string(),
            Self::RenderBusy => RENDER_BUSY_MESSAGE.to_string(),
            Self::Timeout => TIMEOUT_MESSAGE.to_string(),
            Self::Heavy => HEAVY_MESSAGE.to_string(),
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
    request: &ChildRequest,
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
        slug: &request.doc_slug,
        versi: request.doc_version,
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

// ---------------------------------------------------------------------------------------------
// Proses anak `preview:render`
//
// Preview dirender di proses terpisah (binary yang sama, perintah tersembunyi `preview:render`)
// supaya template yang terlalu berat bisa dihentikan: proses anak dibunuh saat waktu habis, dan
// di Linux dibatasi memori (RLIMIT_DATA) serta waktu CPU (RLIMIT_CPU). Thread render di dalam
// proses server tidak bisa dihentikan.
//
// Proses anak merender template yang ditulis orang, jadi ia tidak menerima rahasia server: hanya
// variabel di [`CHILD_ENV_ALLOWED`] yang diteruskan, dan folder kerjanya folder kosong yang baru
// supaya laravel-rust tidak membaca `.env` server.
//
// Protokol: proses induk menulis satu [`ChildRequest`] JSON ke stdin lalu menutupnya. Proses
// anak menulis [`RESULT_MARKER`] diikuti satu [`ChildResponse`] JSON dan baris baru ke stdout.
// Penanda dipakai karena log aplikasi bisa saja diarahkan ke stdout juga. Proses anak yang mati
// tanpa hasil (kehabisan memori, dibunuh sinyal) menjadi [`PreviewError::Heavy`].
// ---------------------------------------------------------------------------------------------

/// Nama perintah console proses anak.
pub const CHILD_COMMAND: &str = "preview:render";
/// Penanda awal hasil di stdout proses anak.
pub const RESULT_MARKER: &[u8] = b"\x1eDOCBOT-PREVIEW-RESULT\x1e";
/// Batas stdin yang dibaca proses anak (source 200 KB, atau template Word dalam base64).
pub const MAX_CHILD_STDIN_BYTES: u64 = 64 * 1024 * 1024;
/// Batas stdout proses anak yang disimpan proses induk. Isinya base64, jadi dokumennya paling
/// besar tiga perempatnya ([`MAX_PREVIEW_DOC_MB`]).
pub const MAX_CHILD_STDOUT_BYTES: usize = 16 * 1024 * 1024;
/// Dokumen preview terbesar yang muat di [`MAX_CHILD_STDOUT_BYTES`], dalam MB.
const MAX_PREVIEW_DOC_MB: usize = MAX_CHILD_STDOUT_BYTES / 4 * 3 / (1024 * 1024);
/// Batas stderr proses anak yang disimpan untuk log.
const MAX_CHILD_STDERR_BYTES: usize = 16 * 1024;
/// Batas memori data proses anak (Linux, RLIMIT_DATA: heap dan memori anonim yang bisa
/// ditulis), dalam MB. Preview 6 foto dari template bawaan butuh sekitar 24 MB. Bisa diubah lewat
/// `PREVIEW_MEMORY_LIMIT_MB`; `0` mematikan batas memori.
pub const DEFAULT_CHILD_MEMORY_MB: u64 = 256;
/// Batas ruang alamat (Linux, RLIMIT_AS) paling kecil. RLIMIT_AS ikut menghitung memori yang
/// baru dipesan (arena glibc, stack) dan binary dengan font di dalamnya, jadi hanya dipakai
/// sebagai pengaman longgar di belakang RLIMIT_DATA.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const MIN_CHILD_ADDRESS_SPACE: u64 = 1024 * 1024 * 1024;
/// Kalau diisi `1`, proses anak menulis pemakaian memorinya ke stderr sesudah render (Linux),
/// dan server mencatatnya di log. Untuk menentukan `PREVIEW_MEMORY_LIMIT_MB`.
pub const DEBUG_MEM_ENV: &str = "PREVIEW_DEBUG_MEM";
/// Variabel lingkungan server yang diteruskan ke proses anak; yang lain (token bot, URL
/// database, password admin, APP_KEY) tidak.
const CHILD_ENV_ALLOWED: &[&str] = &[
    "PATH",
    // Linux: pustaka di lokasi khusus, kalau server sendiri membutuhkannya.
    "LD_LIBRARY_PATH",
    // Windows: dibutuhkan pustaka sistem saat proses dimulai.
    "SystemRoot",
    "SystemDrive",
    "windir",
    "TEMP",
    "TMP",
    DEBUG_MEM_ENV,
];
/// Batas waktu CPU proses anak (Linux, RLIMIT_CPU), dalam detik.
pub const CHILD_CPU_SECONDS: u64 = 25;
/// Paling lama menunggu proses anak benar-benar berhenti setelah dibunuh.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// Permintaan render untuk proses anak.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChildRequest {
    pub doc_slug: String,
    pub doc_name: String,
    pub doc_version: i32,
    pub schema: DocSchema,
    pub template_label: String,
    pub template: ChildTemplate,
    pub photos: usize,
    /// Waktu dokumen contoh (UTC), dipilih proses induk.
    pub generated_at: DateTime<Utc>,
    /// Bahasa pesan error.
    #[serde(default)]
    pub lang: Lang,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChildTemplate {
    Typst { source: String },
    Docx { bytes_base64: String },
}

/// Jawaban proses anak.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildResponse {
    Ok {
        bytes_base64: String,
        filename: String,
    },
    Error(String),
}

impl ChildRequest {
    fn from_preview(request: PreviewRequest, generated_at: DateTime<Utc>) -> Self {
        Self {
            doc_slug: request.doc_type.slug,
            doc_name: request.doc_type.name,
            doc_version: request.doc_type.version,
            schema: request.schema,
            template_label: request.template_label,
            template: match request.template {
                PreviewTemplate::Typst(source) => ChildTemplate::Typst { source },
                PreviewTemplate::Docx(bytes) => ChildTemplate::Docx {
                    bytes_base64: BASE64.encode(bytes),
                },
            },
            photos: request.photos,
            generated_at,
            lang: lang::current(),
        }
    }

    fn output_format(&self) -> OutputFormat {
        match self.template {
            ChildTemplate::Typst { .. } => OutputFormat::Pdf,
            ChildTemplate::Docx { .. } => OutputFormat::Docx,
        }
    }

    fn doc_type(&self) -> DocTypeRow {
        DocTypeRow {
            id: 0,
            slug: self.doc_slug.clone(),
            name: self.doc_name.clone(),
            description: None,
            output_format: self.output_format().extension().to_string(),
            input_mode: "free".into(),
            schema_json: "{}".into(),
            is_active: true,
            family: None,
            version: self.doc_version,
        }
    }
}

/// Render satu permintaan di proses ini: foto dan isian contoh, lalu Typst atau Word. Dipakai
/// proses anak; tidak menyentuh database atau berkas.
pub fn render_child_request(request: &ChildRequest) -> Result<(Vec<u8>, String), String> {
    if !(1..=MAX_PREVIEW_PHOTOS).contains(&request.photos) {
        return Err(tr!("The number of sample photos must be 1 to {MAX_PREVIEW_PHOTOS}.", "Jumlah foto contoh harus 1 sampai {MAX_PREVIEW_PHOTOS}."
        ));
    }
    let format = request.output_format();
    let ts = wib_timestamp(request.generated_at);
    let photos = sample_photos(request.photos, &request.schema);
    let ctx = sample_context(&request.doc_type(), &request.schema, photos, &ts);
    let bytes = match &request.template {
        ChildTemplate::Typst { source } => render_typst_pdf(source, &ctx),
        ChildTemplate::Docx { bytes_base64 } => {
            let bytes = BASE64
                .decode(bytes_base64)
                .map_err(|e| tr!("The Word template is damaged: {e}", "Template Word rusak: {e}"))?;
            render_docx(&bytes, &ctx)
        }
    }
    .map_err(|e| e.to_string())?;
    Ok((bytes, preview_filename(request, &ctx, &ts, format)))
}

/// Isi stdin proses anak menjadi jawabannya. Panic di renderer menjadi error, bukan crash.
pub fn answer_child_input(input: &[u8]) -> ChildResponse {
    let request: ChildRequest = match serde_json::from_slice(input) {
        Ok(request) => request,
        Err(e) => {
            return ChildResponse::Error(tr!("The preview request is not valid: {e}", "Permintaan preview tidak valid: {e}"));
        }
    };
    lang::sync_scope(request.lang, || answer_child_request(&request))
}

fn answer_child_request(request: &ChildRequest) -> ChildResponse {
    let rendered = std::panic::catch_unwind(|| render_child_request(request));
    match rendered {
        Ok(Ok((bytes, filename))) => ChildResponse::Ok {
            bytes_base64: BASE64.encode(bytes),
            filename,
        },
        Ok(Err(error)) => ChildResponse::Error(error),
        Err(_) => {
            ChildResponse::Error(pick("The renderer stopped unexpectedly while making the preview.", "Renderer berhenti tidak terduga saat membuat preview.").into())
        }
    }
}

/// Isi stdout proses anak untuk satu jawaban.
pub fn encode_child_output(response: &ChildResponse) -> Vec<u8> {
    let mut out = RESULT_MARKER.to_vec();
    out.extend(serde_json::to_vec(response).expect("jawaban preview selalu bisa jadi JSON"));
    out.push(b'\n');
    out
}

/// Jawaban terakhir di stdout proses anak, melewati baris log sebelum penanda.
pub fn parse_child_output(stdout: &[u8]) -> Option<ChildResponse> {
    let start = stdout
        .windows(RESULT_MARKER.len())
        .rposition(|w| w == RESULT_MARKER)?
        + RESULT_MARKER.len();
    let rest = &stdout[start..];
    let end = rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
    serde_json::from_slice(&rest[..end]).ok()
}

/// Isi perintah `preview:render`: baca permintaan dari stdin, tulis jawaban ke stdout.
pub fn run_child_stdio() -> std::io::Result<()> {
    use std::io::{Read, Write};
    let mut input = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_CHILD_STDIN_BYTES + 1)
        .read_to_end(&mut input)?;
    let response = if input.len() as u64 > MAX_CHILD_STDIN_BYTES {
        ChildResponse::Error(pick("The preview data is too large.", "Data preview terlalu besar.").into())
    } else {
        answer_child_input(&input)
    };
    #[cfg(target_os = "linux")]
    if std::env::var(DEBUG_MEM_ENV).is_ok_and(|v| v == "1") {
        report_memory_usage();
    }
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&encode_child_output(&response))?;
    stdout.flush()
}

/// Tulis puncak ruang alamat (VmPeak), puncak RAM (VmHWM), dan memori data (VmData, yang dibatasi
/// RLIMIT_DATA) proses ini ke stderr.
#[cfg(target_os = "linux")]
fn report_memory_usage() {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    for line in status.lines() {
        if ["VmPeak:", "VmHWM:", "VmData:"]
            .iter()
            .any(|key| line.starts_with(key))
        {
            eprintln!("preview {line}");
        }
    }
}

/// Program dan folder kerja proses anak; default binary ini sendiri di folder kosong baru.
static CHILD_PROGRAM: RwLock<Option<(PathBuf, Option<PathBuf>)>> = RwLock::new(None);
/// Batas waktu pengganti untuk test, dalam milidetik (`0` = [`PREVIEW_TIMEOUT`]).
static TIMEOUT_OVERRIDE_MS: AtomicU64 = AtomicU64::new(0);
/// Batas memori pengganti untuk test, dalam MB (`u64::MAX` = tidak diganti).
static MEMORY_OVERRIDE_MB: AtomicU64 = AtomicU64::new(u64::MAX);
/// Proses anak yang waktunya habis belum juga berhenti setelah dibunuh.
static DRAINING: AtomicBool = AtomicBool::new(false);

/// Jalankan proses anak dari `program` di folder `cwd`, bukan binary ini. Untuk test integrasi:
/// binary test bukan binary aplikasi.
#[doc(hidden)]
pub fn set_child_program(program: impl Into<PathBuf>, cwd: Option<PathBuf>) {
    *CHILD_PROGRAM.write().unwrap_or_else(|e| e.into_inner()) = Some((program.into(), cwd));
}

/// Ganti batas waktu preview (`None` = [`PREVIEW_TIMEOUT`]). Untuk test.
#[doc(hidden)]
pub fn set_timeout_for_tests(timeout: Option<Duration>) {
    let ms = timeout.map_or(0, |t| t.as_millis().max(1) as u64);
    TIMEOUT_OVERRIDE_MS.store(ms, Ordering::SeqCst);
}

/// Ganti batas memori proses anak dalam MB (`None` = ikut `PREVIEW_MEMORY_LIMIT_MB`). Untuk test.
#[doc(hidden)]
pub fn set_memory_limit_for_tests(mb: Option<u64>) {
    MEMORY_OVERRIDE_MB.store(mb.unwrap_or(u64::MAX), Ordering::SeqCst);
}

/// Tandai proses anak lama "masih diselesaikan". Untuk test.
#[doc(hidden)]
pub fn set_draining_for_tests(on: bool) {
    DRAINING.store(on, Ordering::SeqCst);
}

fn current_timeout() -> Duration {
    match TIMEOUT_OVERRIDE_MS.load(Ordering::SeqCst) {
        0 => PREVIEW_TIMEOUT,
        ms => Duration::from_millis(ms),
    }
}

fn child_program() -> std::io::Result<(PathBuf, Option<PathBuf>)> {
    if let Some(set) = CHILD_PROGRAM
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return Ok(set);
    }
    Ok((std::env::current_exe()?, None))
}

/// Folder kerja kosong untuk satu proses anak; dihapus saat di-drop.
struct ChildDir(PathBuf);

impl ChildDir {
    fn create() -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "docbot-preview-{}-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // Gagal kalau foldernya sudah ada, jadi isinya pasti kosong.
        std::fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for ChildDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Batas memori proses anak dalam byte untuk nilai `PREVIEW_MEMORY_LIMIT_MB` (default
/// [`DEFAULT_CHILD_MEMORY_MB`]): (RLIMIT_DATA, RLIMIT_AS). `None` kalau dimatikan dengan `0`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn memory_limits(setting: Option<&str>) -> Option<(u64, u64)> {
    let mb = setting
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_CHILD_MEMORY_MB);
    if mb == 0 {
        return None;
    }
    let data = mb.saturating_mul(1024 * 1024);
    Some((data, data.saturating_mul(4).max(MIN_CHILD_ADDRESS_SPACE)))
}

/// Batas memori yang berlaku sekarang: pengganti dari test, atau `PREVIEW_MEMORY_LIMIT_MB`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn child_memory_limits() -> Option<(u64, u64)> {
    let setting = match MEMORY_OVERRIDE_MB.load(Ordering::SeqCst) {
        u64::MAX => std::env::var("PREVIEW_MEMORY_LIMIT_MB").ok(),
        mb => Some(mb.to_string()),
    };
    memory_limits(setting.as_deref())
}

/// Batas memori dan CPU untuk proses anak, dipasang sesudah `fork` dan sebelum `exec`. Semua
/// nilai dihitung di proses induk; batas keras yang diwarisi (misalnya dari container) tidak bisa
/// dinaikkan, jadi nilai yang lebih besar diturunkan ke batas itu.
#[cfg(target_os = "linux")]
fn limit_child(command: &mut Command) {
    let limit = |resource, soft: u64, hard: u64| {
        let mut inherited = libc::rlimit {
            rlim_cur: libc::RLIM_INFINITY,
            rlim_max: libc::RLIM_INFINITY,
        };
        // SAFETY: getrlimit hanya mengisi `inherited`. Kalau gagal, `inherited` tetap tanpa batas.
        unsafe { libc::getrlimit(resource, &mut inherited) };
        let limit = libc::rlimit {
            rlim_cur: (soft as libc::rlim_t).min(inherited.rlim_max),
            rlim_max: (hard as libc::rlim_t).min(inherited.rlim_max),
        };
        (resource, limit)
    };
    let memory = child_memory_limits().map(|(data, address_space)| {
        [
            limit(libc::RLIMIT_DATA, data, data),
            limit(libc::RLIMIT_AS, address_space, address_space),
        ]
    });
    // SIGXCPU di batas lunak, SIGKILL satu detik sesudahnya.
    let cpu = limit(libc::RLIMIT_CPU, CHILD_CPU_SECONDS, CHILD_CPU_SECONDS + 1);
    // SAFETY: closure hanya memanggil setrlimit (async-signal-safe) dengan nilai Copy yang sudah
    // dihitung, tanpa alokasi atau kunci.
    unsafe {
        command.pre_exec(move || {
            for (resource, limit) in memory.iter().flatten().chain(std::iter::once(&cpu)) {
                if libc::setrlimit(*resource, limit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

/// Perintah proses anak: `preview:render` di folder `dir`, dengan lingkungan tanpa rahasia dan
/// (di Linux) batas memori dan CPU.
#[doc(hidden)]
pub fn child_command(program: &Path, dir: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .arg(CHILD_COMMAND)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_clear()
        .envs(
            CHILD_ENV_ALLOWED
                .iter()
                .filter_map(|name| Some((name, std::env::var_os(name)?))),
        )
        // Proses anak kecil: satu thread runtime, satu thread Typst, sedikit arena malloc.
        .env("TOKIO_WORKER_THREADS", "1")
        .env("RAYON_NUM_THREADS", "1")
        .env("MALLOC_ARENA_MAX", "2")
        .env("DISCORD_ENABLE_GATEWAY", "false");
    #[cfg(target_os = "linux")]
    limit_child(&mut command);
    command
}

/// Baca semua isi `reader`, simpan paling banyak `cap` byte. `true` kalau ada yang dibuang.
async fn read_capped(mut reader: impl AsyncRead + Unpin, cap: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut overflow = false;
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = cap.saturating_sub(kept.len());
                kept.extend_from_slice(&chunk[..n.min(room)]);
                overflow |= n > room;
            }
        }
    }
    (kept, overflow)
}

struct ChildRun {
    stdout: Vec<u8>,
    stdout_overflow: bool,
    stderr: Vec<u8>,
    status: std::io::Result<std::process::ExitStatus>,
}

/// Kirim permintaan, baca stdout dan stderr sampai habis, lalu tunggu proses selesai.
async fn talk_to_child(child: &mut Child, input: Vec<u8>) -> ChildRun {
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let write = async move {
        if let Some(mut stdin) = stdin {
            // Proses anak yang mati lebih dulu menutup pipa; hasilnya tetap dinilai dari stdout.
            let _ = stdin.write_all(&input).await;
            let _ = stdin.shutdown().await;
        }
    };
    let read_out = async move {
        match stdout {
            Some(out) => read_capped(out, MAX_CHILD_STDOUT_BYTES).await,
            None => (Vec::new(), false),
        }
    };
    let read_err = async move {
        match stderr {
            Some(err) => read_capped(err, MAX_CHILD_STDERR_BYTES).await.0,
            None => Vec::new(),
        }
    };
    let ((), (stdout, stdout_overflow), stderr) = tokio::join!(write, read_out, read_err);
    let status = child.wait().await;
    ChildRun {
        stdout,
        stdout_overflow,
        stderr,
        status,
    }
}

/// Yang ditahan selama proses anak hidup: kunci preview, slot render, dan folder kerjanya.
type HeldByChild = (SemaphorePermit<'static>, RenderSlot, Option<ChildDir>);

/// Bunuh proses anak dan tunggu sampai berhenti. Yang ditahannya (`held`) baru lepas sesudahnya;
/// kalau proses belum berhenti juga, semuanya dilepas di latar belakang dan permintaan berikutnya
/// mendapat [`PreviewError::Draining`].
async fn kill_child(mut child: Child, held: HeldByChild) {
    let _ = child.start_kill();
    if tokio::time::timeout(KILL_WAIT, child.wait()).await.is_ok() {
        drop(held);
        return;
    }
    DRAINING.store(true, Ordering::SeqCst);
    tracing::warn!("Proses preview belum berhenti setelah dibunuh; kunci preview ditahan");
    tokio::spawn(async move {
        let _ = child.wait().await;
        drop(held);
        DRAINING.store(false, Ordering::SeqCst);
    });
}

/// Render satu preview di proses anak. Hanya satu preview berjalan sekaligus
/// ([`PreviewError::Busy`]), dan hanya kalau ada slot render bersama yang kosong
/// ([`PreviewError::RenderBusy`]). Yang lebih lama dari [`PREVIEW_TIMEOUT`] dibunuh dan menjadi
/// [`PreviewError::Timeout`]; proses anak yang mati tanpa hasil menjadi [`PreviewError::Heavy`].
/// Tidak menyentuh database.
pub async fn render_preview(
    request: PreviewRequest,
) -> Result<(Vec<u8>, String, OutputFormat), PreviewError> {
    if !(1..=MAX_PREVIEW_PHOTOS).contains(&request.photos) {
        return Err(PreviewError::Invalid(tr!("The number of sample photos must be 1 to {MAX_PREVIEW_PHOTOS}.", "Jumlah foto contoh harus 1 sampai {MAX_PREVIEW_PHOTOS}."
        )));
    }
    let gate = PREVIEW_LOCK.try_acquire().map_err(|_| {
        if DRAINING.load(Ordering::SeqCst) {
            PreviewError::Draining
        } else {
            PreviewError::Busy
        }
    })?;
    let slot = render_limit::try_acquire().ok_or(PreviewError::RenderBusy)?;
    let format = request.template.output_format();
    let input = serde_json::to_vec(&ChildRequest::from_preview(request, Utc::now()))
        .map_err(|e| PreviewError::Template(tr!("The preview request is not valid: {e}", "Permintaan preview tidak valid: {e}")))?;

    let cannot_run = |e| PreviewError::Template(tr!("The preview can't be started: {e}", "Preview tidak bisa dijalankan: {e}"));
    let (program, cwd) = child_program().map_err(cannot_run)?;
    let (cwd, child_dir) = match cwd {
        Some(cwd) => (cwd, None),
        None => {
            let dir = ChildDir::create().map_err(cannot_run)?;
            (dir.0.clone(), Some(dir))
        }
    };
    let mut command = child_command(&program, &cwd);
    let mut child = command.spawn().map_err(|e| {
        PreviewError::Template(tr!("The preview can't be started ({}): {e}", "Preview tidak bisa dijalankan ({}): {e}",
            program.display()
        ))
    })?;

    let run = match tokio::time::timeout(current_timeout(), talk_to_child(&mut child, input)).await
    {
        Ok(run) => run,
        Err(_) => {
            kill_child(child, (gate, slot, child_dir)).await;
            return Err(PreviewError::Timeout);
        }
    };
    drop((gate, slot, child_dir));
    if std::env::var(DEBUG_MEM_ENV).is_ok_and(|v| v == "1") {
        let stderr = String::from_utf8_lossy(&run.stderr);
        tracing::info!(stderr = %stderr.trim(), "Pemakaian memori proses preview");
    }

    let response = if run.stdout_overflow {
        None
    } else {
        parse_child_output(&run.stdout)
    };
    match response {
        Some(ChildResponse::Ok {
            bytes_base64,
            filename,
        }) => {
            let bytes = BASE64
                .decode(bytes_base64)
                .map_err(|e| PreviewError::Template(tr!("The preview result is damaged: {e}", "Hasil preview rusak: {e}")))?;
            Ok((bytes, filename, format))
        }
        Some(ChildResponse::Error(error)) => Err(PreviewError::Template(trim_error(&error))),
        None if run.stdout_overflow => Err(PreviewError::Template(tr!("The preview result is larger than {MAX_PREVIEW_DOC_MB} MB.", "Hasil preview lebih dari {MAX_PREVIEW_DOC_MB} MB."
        ))),
        None => {
            let stderr = String::from_utf8_lossy(&run.stderr);
            tracing::warn!(
                status = ?run.status,
                stderr = %stderr.trim(),
                "Proses preview berhenti tanpa hasil"
            );
            Err(PreviewError::Heavy)
        }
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

    fn child_request(source: &str, photos: usize) -> ChildRequest {
        ChildRequest::from_preview(
            PreviewRequest {
                doc_type: doc_type(),
                schema: DocSchema::default(),
                template_label: "Standar".into(),
                template: PreviewTemplate::Typst(source.into()),
                photos,
            },
            Utc::now(),
        )
    }

    /// Request → JSON stdin → answer → stdout with log lines around it → parsed answer.
    fn through_protocol(request: &ChildRequest) -> ChildResponse {
        let input = serde_json::to_vec(request).unwrap();
        let mut stdout = b"2026-12-21T12:00:00Z INFO log line on stdout\n".to_vec();
        stdout.extend(encode_child_output(&answer_child_input(&input)));
        stdout.extend(b"INFO shutting down\n");
        parse_child_output(&stdout).expect("answer after the marker")
    }

    fn error_of(response: ChildResponse) -> String {
        match response {
            ChildResponse::Error(error) => error,
            ok => panic!("expected an error, got {ok:?}"),
        }
    }

    #[test]
    fn child_renders_pdf_through_the_protocol() {
        let response = through_protocol(&child_request("Halo", 6));
        let ChildResponse::Ok {
            bytes_base64,
            filename,
        } = response
        else {
            panic!("{response:?}");
        };
        assert!(BASE64.decode(bytes_base64).unwrap().starts_with(b"%PDF"));
        assert!(
            filename.starts_with("d2p-") && filename.ends_with(".pdf"),
            "{filename}"
        );
    }

    #[test]
    fn child_renders_docx_from_base64() {
        let mut request = child_request("", 2);
        request.template = ChildTemplate::Docx {
            bytes_base64: BASE64
                .encode(crate::services::docx_gen::build_starter_docx().expect("starter docx")),
        };
        let ChildResponse::Ok {
            bytes_base64,
            filename,
        } = through_protocol(&request)
        else {
            panic!("docx preview failed");
        };
        assert!(BASE64.decode(bytes_base64).unwrap().starts_with(b"PK"));
        assert!(filename.ends_with(".docx"), "{filename}");
    }

    #[test]
    fn child_reports_template_errors() {
        let error = error_of(through_protocol(&child_request("#tidak_ada()", 1)));
        assert!(error.contains("tidak_ada"), "{error}");
        // No file access: only the in-memory sample photos exist.
        let error = error_of(through_protocol(&child_request("#read(\".env\")", 1)));
        assert!(error.contains(".env"), "{error}");
        let pages = "#for i in range(121) [#if i > 0 { pagebreak() } x]";
        let error = error_of(through_protocol(&child_request(pages, 1)));
        assert!(error.contains("121 halaman"), "{error}");
        let mut request = child_request(pages, 1);
        request.lang = Lang::En;
        let error = error_of(through_protocol(&request));
        assert!(error.contains("121 pages"), "{error}");
        let error = error_of(through_protocol(&child_request("Halo", 7)));
        assert!(error.contains("1 sampai 6"), "{error}");
        let error = error_of(answer_child_input(b"{bukan json"));
        assert!(error.contains("tidak valid"), "{error}");
    }

    #[test]
    fn child_output_without_a_complete_answer_is_rejected() {
        assert_eq!(parse_child_output(b""), None);
        assert_eq!(parse_child_output(b"INFO only logs\n"), None);
        let mut cut = encode_child_output(&ChildResponse::Error("x".into()));
        cut.truncate(cut.len() - 4);
        assert_eq!(parse_child_output(&cut), None);
        // The last answer wins.
        let mut two = encode_child_output(&ChildResponse::Error("a".into()));
        two.extend(encode_child_output(&ChildResponse::Error("b".into())));
        assert_eq!(error_of(parse_child_output(&two).unwrap()), "b");
    }

    #[tokio::test]
    async fn read_capped_keeps_the_cap_and_drains_the_rest() {
        let data = vec![7u8; 200 * 1024];
        let (kept, overflow) = read_capped(data.as_slice(), 1000).await;
        assert_eq!((kept.len(), overflow), (1000, true));
        let (kept, overflow) = read_capped(&data[..1000], 1000).await;
        assert_eq!((kept.len(), overflow), (1000, false));
    }

    #[test]
    fn memory_limits_use_data_with_a_loose_address_space() {
        const MB: u64 = 1024 * 1024;
        let default = Some((256 * MB, 1024 * MB));
        assert_eq!(memory_limits(None), default);
        assert_eq!(memory_limits(Some("bukan angka")), default);
        // Small limits keep at least 1 GB of address space, large ones four times the data.
        assert_eq!(memory_limits(Some(" 64 ")), Some((64 * MB, 1024 * MB)));
        assert_eq!(memory_limits(Some("512")), Some((512 * MB, 2048 * MB)));
        assert_eq!(memory_limits(Some("0")), None);
        // No overflow on absurd values.
        let max = u64::MAX.to_string();
        assert_eq!(memory_limits(Some(&max)), Some((u64::MAX, u64::MAX)));
    }

    #[test]
    fn largest_normal_preview_fits_the_stdout_cap() {
        for source in [
            crate::services::seeder::STARTER_D2P_TYPST,
            crate::services::seeder::STARTER_D2P_V2_TYPST,
        ] {
            let request = child_request(source, MAX_PREVIEW_PHOTOS);
            let input = serde_json::to_vec(&request).unwrap();
            let response = answer_child_input(&input);
            assert!(matches!(response, ChildResponse::Ok { .. }), "{response:?}");
            let size = encode_child_output(&response).len();
            println!("6-photo preview on stdout: {} KB", size / 1024);
            assert!(size < MAX_CHILD_STDOUT_BYTES / 8, "{size} bytes");
        }
    }

    #[test]
    fn child_dir_is_new_empty_and_removed() {
        let (a, b) = (ChildDir::create().unwrap(), ChildDir::create().unwrap());
        assert_ne!(a.0, b.0);
        assert_eq!(std::fs::read_dir(&a.0).unwrap().count(), 0);
        let path = a.0.clone();
        drop(a);
        assert!(!path.exists());
    }
}
