use std::collections::BTreeMap;

use anyhow::{Result, anyhow};
use typst::foundations::{Array, Dict, IntoValue, Value};
use typst_as_lib::TypstEngine;
use typst_as_lib::typst_kit_options::TypstKitFontOptions;

use crate::domain::lang::tr;
use crate::services::image_proc::ProcessedImage;

#[derive(Debug, Clone)]
pub struct RenderFieldItem {
    pub key: String,
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone)]
pub struct RenderPhotoItem {
    pub index: usize,
    pub section_key: Option<String>,
    pub section_label: String,
    pub caption: String,
    pub image: ProcessedImage,
}

#[derive(Debug, Clone)]
pub struct RenderSectionItem {
    pub key: String,
    pub label: String,
    pub photo_indices: Vec<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct CreatorInfo {
    pub discord_id: String,
    pub display_name: String,
    pub username: String,
    pub role: String,
}

#[derive(Debug, Clone)]
pub struct DocumentRenderContext {
    pub doc_name: String,
    pub doc_slug: String,
    pub generated_at: String,
    pub generated_date: String,
    pub generated_time: String,
    pub generated_by: String,
    pub creator: CreatorInfo,
    pub fields: BTreeMap<String, String>,
    pub field_list: Vec<RenderFieldItem>,
    pub photos: Vec<RenderPhotoItem>,
    pub sections: Vec<RenderSectionItem>,
}

/// Halaman PDF paling banyak. Dicek setelah kompilasi dan sebelum ekspor PDF, yang memakan
/// memori per halaman.
pub const MAX_PAGES: usize = 120;

/// The sRGB profile Typst itself writes into a PDF (from krilla, CC0).
const SRGB_PROFILE: &[u8] = include_bytes!("../../resources/icc/sRGB-v4.icc");

/// The photo as a PDF of one page, one point per pixel, with the JPEG inside as it is. Typst keeps
/// every JPEG decoded until the document is done, over 4 MB each, although the finished PDF only
/// needs the JPEG itself. It never decodes the photos in a PDF.
///
/// The photo names its color profile: Typst puts the page in a group that has one, and Microsoft
/// Edge shows a photo without a profile in such a group far too dark.
fn photo_as_pdf(photo: &ProcessedImage) -> Vec<u8> {
    let (width, height) = (photo.width, photo.height);
    let draw = format!("q {width} 0 0 {height} 0 0 cm /P Do Q");
    // Each object, and its stream if it has one.
    let objects: [(String, Option<&[u8]>); 6] = [
        ("<</Type/Catalog/Pages 2 0 R>>".into(), None),
        ("<</Type/Pages/Kids[3 0 R]/Count 1>>".into(), None),
        (
            format!(
                "<</Type/Page/Parent 2 0 R/MediaBox[0 0 {width} {height}]\
                 /Resources<</XObject<</P 5 0 R>>>>/Contents 4 0 R>>"
            ),
            None,
        ),
        (format!("<</Length {}>>", draw.len()), Some(draw.as_bytes())),
        // `process_image` always writes RGB.
        (
            format!(
                "<</Type/XObject/Subtype/Image/Width {width}/Height {height}\
                 /ColorSpace[/ICCBased 6 0 R]/BitsPerComponent 8/Filter/DCTDecode/Length {}>>",
                photo.jpeg_bytes.len()
            ),
            Some(&photo.jpeg_bytes),
        ),
        (format!("<</N 3/Length {}>>", SRGB_PROFILE.len()), Some(SRGB_PROFILE)),
    ];
    let mut pdf = Vec::with_capacity(photo.jpeg_bytes.len() + 2048);
    pdf.extend_from_slice(b"%PDF-1.7\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (i, (object, stream)) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{object}", i + 1).as_bytes());
        if let Some(stream) = stream {
            pdf.extend_from_slice(b"stream\n");
            pdf.extend_from_slice(stream);
            pdf.extend_from_slice(b"\nendstream");
        }
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let table = pdf.len();
    let size = objects.len() + 1;
    pdf.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!("trailer\n<</Size {size}/Root 1 0 R>>\nstartxref\n{table}\n%%EOF\n").as_bytes(),
    );
    pdf
}

/// Compile a Typst `.typ` template into PDF bytes purely in Rust (no external binaries).
pub fn render_typst_pdf(template_source: &str, ctx: &DocumentRenderContext) -> Result<Vec<u8>> {
    let mut virtual_files: Vec<(String, Vec<u8>)> = Vec::with_capacity(ctx.photos.len());
    let mut photo_paths: Vec<String> = Vec::with_capacity(ctx.photos.len());

    for (i, photo) in ctx.photos.iter().enumerate() {
        let vpath = format!("media/photo_{}.pdf", i + 1);
        photo_paths.push(vpath.clone());
        virtual_files.push((vpath, photo_as_pdf(&photo.image)));
    }

    let mut fields_dict = Dict::new();
    for (k, v) in &ctx.fields {
        fields_dict.insert(k.clone().into(), v.clone().into_value());
    }

    let field_list_arr: Array = ctx
        .field_list
        .iter()
        .map(|f| {
            let mut d = Dict::new();
            d.insert("key".into(), f.key.clone().into_value());
            d.insert("label".into(), f.label.clone().into_value());
            d.insert("value".into(), f.value.clone().into_value());
            Value::Dict(d)
        })
        .collect();

    let photo_dicts: Vec<Value> = ctx
        .photos
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut d = Dict::new();
            d.insert("index".into(), (p.index as i64).into_value());
            d.insert("path".into(), photo_paths[i].clone().into_value());
            d.insert(
                "section_key".into(),
                p.section_key.clone().unwrap_or_default().into_value(),
            );
            d.insert("section_label".into(), p.section_label.clone().into_value());
            d.insert("caption".into(), p.caption.clone().into_value());
            d.insert("width".into(), (p.image.width as i64).into_value());
            d.insert("height".into(), (p.image.height as i64).into_value());
            Value::Dict(d)
        })
        .collect();

    let sections_arr: Array = ctx
        .sections
        .iter()
        .map(|sec| {
            let sec_photos: Array = sec
                .photo_indices
                .iter()
                .filter_map(|idx| photo_dicts.get(*idx).cloned())
                .collect();
            let mut d = Dict::new();
            d.insert("key".into(), sec.key.clone().into_value());
            d.insert("label".into(), sec.label.clone().into_value());
            d.insert("photos".into(), Value::Array(sec_photos));
            Value::Dict(d)
        })
        .collect();

    let mut creator_dict = Dict::new();
    creator_dict.insert("id".into(), ctx.creator.discord_id.clone().into_value());
    creator_dict.insert("name".into(), ctx.creator.display_name.clone().into_value());
    creator_dict.insert("username".into(), ctx.creator.username.clone().into_value());
    creator_dict.insert("role".into(), ctx.creator.role.clone().into_value());

    let mut inputs = Dict::new();
    inputs.insert("doc_name".into(), ctx.doc_name.clone().into_value());
    inputs.insert("doc_slug".into(), ctx.doc_slug.clone().into_value());
    inputs.insert("generated_at".into(), ctx.generated_at.clone().into_value());
    inputs.insert("generated_date".into(), ctx.generated_date.clone().into_value());
    inputs.insert("generated_time".into(), ctx.generated_time.clone().into_value());
    inputs.insert("generated_by".into(), ctx.generated_by.clone().into_value());
    inputs.insert("generated_by_name".into(), ctx.generated_by.clone().into_value());
    inputs.insert("generated_by_id".into(), ctx.creator.discord_id.clone().into_value());
    inputs.insert("generated_by_username".into(), ctx.creator.username.clone().into_value());
    inputs.insert("generated_by_role".into(), ctx.creator.role.clone().into_value());
    inputs.insert("creator".into(), Value::Dict(creator_dict));
    inputs.insert("fields".into(), Value::Dict(fields_dict));
    inputs.insert("field_list".into(), Value::Array(field_list_arr));
    inputs.insert("photos".into(), Value::Array(photo_dicts.into_iter().collect()));
    inputs.insert("sections".into(), Value::Array(sections_arr));

    let engine = TypstEngine::builder()
        .main_file(template_source)
        .search_fonts_with(
            TypstKitFontOptions::default()
                .include_system_fonts(false)
                .include_embedded_fonts(true),
        )
        // Handed over, not copied.
        .with_static_file_resolver(virtual_files.iter_mut().map(|(k, v)| (k.as_str(), std::mem::take(v))))
        .build();

    let compiled = engine.compile_with_input(inputs);
    let doc: typst_layout::PagedDocument = compiled.output.map_err(|err| {
        anyhow!(tr!("Could not compile the Typst PDF template: {err}", "Gagal kompilasi template Typst PDF: {err}"))
    })?;

    let pages = doc.pages().len();
    if pages > MAX_PAGES {
        anyhow::bail!(
            tr!("The document is too long: {pages} pages, at most {MAX_PAGES} pages. Check the loops or page breaks in the template.", "Dokumen terlalu panjang: {pages} halaman, paling banyak {MAX_PAGES} halaman. \
             Periksa perulangan atau pemisah halaman di template."
        ));
    }

    let pdf_bytes = typst_pdf::pdf(&doc, &Default::default())
        .map_err(|err| anyhow!(tr!("Could not export the PDF from Typst: {err:?}", "Gagal mengekspor PDF dari Typst: {err:?}")))?;

    Ok(pdf_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::image_proc::make_placeholder_jpeg;

    fn sample_ctx() -> DocumentRenderContext {
        let jpeg = make_placeholder_jpeg(400, 250).unwrap();
        let mut fields = BTreeMap::new();
        fields.insert("project_name".into(), "Billing API".into());
        fields.insert("release_version".into(), "v2.4.0".into());

        DocumentRenderContext {
            doc_name: "D2P (Document to Production)".into(),
            doc_slug: "d2p".into(),
            generated_at: "19/12/2026 14:00 WIB".into(),
            generated_date: "19/12/2026".into(),
            generated_time: "14:00".into(),
            generated_by: "Budi Santoso".into(),
            creator: CreatorInfo {
                discord_id: "809545341077946398".into(),
                display_name: "Budi Santoso".into(),
                username: "budi".into(),
                role: "admin".into(),
            },
            fields,
            field_list: vec![
                RenderFieldItem {
                    key: "project_name".into(),
                    label: "Nama Aplikasi".into(),
                    value: "Billing API".into(),
                },
                RenderFieldItem {
                    key: "release_version".into(),
                    label: "Versi".into(),
                    value: "v2.4.0".into(),
                },
            ],
            photos: vec![RenderPhotoItem {
                index: 1,
                section_key: Some("pre_check".into()),
                section_label: "Pre-Check".into(),
                caption: "Smoke test green".into(),
                image: ProcessedImage {
                    jpeg_bytes: jpeg,
                    width: 400,
                    height: 250,
                },
            }],
            sections: vec![RenderSectionItem {
                key: "pre_check".into(),
                label: "Pre-Check".into(),
                photo_indices: vec![0],
            }],
        }
    }

    #[test]
    fn renders_starter_d2p_typst_template_with_photo() {
        let tpl = include_str!("../../resources/templates/d2p_starter.typ");
        let pdf = render_typst_pdf(tpl, &sample_ctx()).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
        assert!(pdf.len() > 1000);
    }

    #[test]
    fn renders_d2p_v2_template_with_creator_and_date() {
        let tpl = include_str!("../../resources/templates/d2p_v2.typ");
        assert!(tpl.contains("Dibuat oleh: #inputs.generated_by"));
        assert!(tpl.contains("Tanggal: #inputs.generated_date #inputs.generated_time WIB"));
        let pdf = render_typst_pdf(tpl, &sample_ctx()).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
        assert!(pdf.len() > 1000);
    }

    /// `checks` runs inside the template, after the photos of these sizes.
    fn check_capture_d2p(sizes: &[(u32, u32)], checks: &str) {
        let tpl = include_str!("../../resources/templates/d2p_v3_full.typ");
        let mut ctx = sample_ctx();
        let sample = ctx.photos[0].clone();
        ctx.photos = sizes
            .iter()
            .enumerate()
            .map(|(i, &(width, height))| {
                let mut photo = sample.clone();
                photo.index = i + 1;
                (photo.image.width, photo.image.height) = (width, height);
                photo
            })
            .collect();
        let source = format!(
            "{tpl}\n#let baris = baris-foto\n#let tinggi = tinggi-baris(baris)\n\
             #let mm(x) = calc.round(x / 1mm, digits: 1)\n\
             #let halaman(n) = context assert.eq(counter(page).final().first(), n)\n{checks}"
        );
        if let Err(err) = render_typst_pdf(&source, &ctx) {
            panic!("{sizes:?}: {err}");
        }
    }

    #[test]
    fn capture_d2p_fills_the_page_width_and_keeps_the_order() {
        check_capture_d2p(&[], "#assert.eq(baris, ())\n#halaman(1)");
        // Wide photos get a row each, two rows per page.
        check_capture_d2p(
            &[(1600, 900); 10],
            "#assert.eq(baris.len(), 10)\n#assert(baris.all(penuh))\n#halaman(5)",
        );
        check_capture_d2p(&[(1600, 1200); 5], "#assert(baris.all(penuh))\n#halaman(3)");
        // Phone screenshots go side by side until the row is as wide as the page.
        check_capture_d2p(
            &[(1080, 2340); 7],
            "#assert.eq(baris.map(b => b.len()), (3, 3, 1))\n\
             #assert(penuh(baris.first()) and not penuh(baris.last()))\n\
             #assert.eq(tinggi.at(1), tinggi.at(2))\n#halaman(2)",
        );
        // An almost square window keeps its own size, also below a very wide one.
        check_capture_d2p(&[(3840, 1080), (1000, 900)], "#assert.eq(tinggi.last(), tinggi-maks)");
        // Neighbours only: the order never changes. A long scroll gets its own row.
        check_capture_d2p(
            &[(1600, 900), (900, 1600), (1200, 1200), (1600, 500), (900, 1600), (1080, 5000)],
            "#assert.eq(baris.map(b => b.map(f => f.index)), ((1,), (2, 3), (4,), (5,), (6,)))\n\
             #assert.eq(mm(tinggi-penuh(baris.at(1))), 111.4)\n#assert(not penuh(baris.last()))",
        );
        // The smallest and the most extreme sizes still render.
        check_capture_d2p(&[(1, 1), (1600, 1), (1, 5000), (120, 80)], "");
    }

    #[test]
    fn photos_go_into_the_document_without_being_decoded() {
        let mut ctx = sample_ctx();
        // Nothing can decode this, so a document that has it never tried to.
        let undecodable = b"\xFF\xD8\xFF not a real photo \xFF\xD9".repeat(50);
        ctx.photos[0].image.jpeg_bytes = undecodable.clone();
        for tpl in [
            include_str!("../../resources/templates/d2p_starter.typ"),
            include_str!("../../resources/templates/d2p_v2.typ"),
            include_str!("../../resources/templates/d2p_v3_full.typ"),
        ] {
            // Without a size, a photo is as large as before: one point per pixel.
            let size = "#for p in sys.inputs.photos { context assert.eq(measure(image(p.path)), \
                        (width: 400pt, height: 250pt)) }";
            let pdf = render_typst_pdf(&format!("{tpl}\n{size}"), &ctx).unwrap();
            let photos = pdf.windows(undecodable.len()).filter(|part| *part == undecodable);
            assert_eq!(photos.count(), 1);
            // Microsoft Edge shows photos without a color profile far too dark.
            let text = String::from_utf8_lossy(&pdf);
            let photo = text.split("endobj").find(|object| object.contains("/DCTDecode")).unwrap();
            assert!(photo.contains("/ICCBased") && !text.contains("/DeviceRGB"), "{photo}");
        }
    }

    #[test]
    fn rejects_documents_longer_than_max_pages() {
        let pages = |n: usize| {
            format!("#set page(width: 4cm, height: 3cm)\n#for i in range({n}) [#if i > 0 {{ pagebreak() }} Hal #i]")
        };
        let ok = render_typst_pdf(&pages(120), &sample_ctx()).unwrap();
        assert!(ok.starts_with(b"%PDF-"));
        let err = render_typst_pdf(&pages(121), &sample_ctx()).unwrap_err().to_string();
        assert!(err.contains("121 halaman") && err.contains("120"), "{err}");
    }
}
