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

/// Compile a Typst `.typ` template into PDF bytes purely in Rust (no external binaries).
pub fn render_typst_pdf(template_source: &str, ctx: &DocumentRenderContext) -> Result<Vec<u8>> {
    let mut virtual_files: Vec<(String, Vec<u8>)> = Vec::with_capacity(ctx.photos.len());
    let mut photo_paths: Vec<String> = Vec::with_capacity(ctx.photos.len());

    for (i, photo) in ctx.photos.iter().enumerate() {
        let vpath = format!("media/photo_{}.jpg", i + 1);
        photo_paths.push(vpath.clone());
        virtual_files.push((vpath, photo.image.jpeg_bytes.clone()));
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

    let static_refs: Vec<(&str, &[u8])> = virtual_files
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_slice()))
        .collect();

    let engine = TypstEngine::builder()
        .main_file(template_source)
        .search_fonts_with(
            TypstKitFontOptions::default()
                .include_system_fonts(false)
                .include_embedded_fonts(true),
        )
        .with_static_file_resolver(static_refs)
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
