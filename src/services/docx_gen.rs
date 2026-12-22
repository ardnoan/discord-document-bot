use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};

use anyhow::{Context, Result};
use quick_xml::escape::escape;
use regex::Regex;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::domain::lang::{pick, tr};
use crate::services::image_proc::make_placeholder_jpeg;
use crate::services::typst_gen::{DocumentRenderContext, RenderPhotoItem};

/// Batas isi satu berkas di dalam template `.docx` setelah dibuka (bukan ukuran terkompresi).
pub const MAX_ENTRY_BYTES: u64 = 20 * 1024 * 1024;
/// Batas isi seluruh berkas di dalam template `.docx` setelah dibuka.
pub const MAX_TOTAL_BYTES: u64 = 30 * 1024 * 1024;

/// Isi semua berkas (bukan folder) di arsip. Berkas yang setelah dibuka lebih dari `max_entry`
/// byte, atau semua berkas yang bersama-sama lebih dari `max_total` byte, ditolak: arsip kecil
/// bisa berisi data raksasa (zip bomb). Ukuran di header ZIP tidak dipercaya; yang dihitung
/// adalah byte yang benar-benar dibaca.
fn read_entries<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    max_entry: u64,
    max_total: u64,
) -> Result<Vec<(String, Vec<u8>)>> {
    let mb = |bytes: u64| bytes.div_ceil(1024 * 1024);
    let mut entries: Vec<(String, Vec<u8>)> = Vec::with_capacity(archive.len());
    let mut total: u64 = 0;
    for i in 0..archive.len() {
        let file = archive.by_index(i)?;
        if file.is_dir() {
            continue;
        }
        let name = file.name()?.to_string();
        let mut buf = Vec::new();
        file.take(max_entry + 1).read_to_end(&mut buf)?;
        let len = buf.len() as u64;
        if len > max_entry {
            anyhow::bail!(
                tr!("The .docx template can't be used: file {name} inside it is larger than {} MB when unpacked.", "Template .docx tidak bisa dipakai: berkas {name} di dalamnya lebih dari {} MB \
                 setelah dibuka.",
                mb(max_entry)
            ));
        }
        total += len;
        if total > max_total {
            anyhow::bail!(
                tr!("The .docx template can't be used: the files inside it are larger than {} MB in total when unpacked.", "Template .docx tidak bisa dipakai: isi seluruh berkas di dalamnya lebih dari {} MB \
                 setelah dibuka.",
                mb(max_total)
            ));
        }
        entries.push((name, buf));
    }
    Ok(entries)
}

/// Pure-Rust DOCX template renderer.
///
/// Supported placeholders in Word `.docx` templates:
/// - Scalar text: `{{doc_name}}`, `{{doc_slug}}`, `{{generated_at}}`, `{{generated_date}}`,
///   `{{generated_time}}`, `{{generated_by}}`,
///   and any metadata field key like `{{project_name}}`, `{{release_version}}`, etc.
/// - Repeating photo block (all photos): `{{#photos}} ... {{/photos}}`
/// - Repeating photo block (per section): `{{#section:KEY}} ... {{/section:KEY}}`
///   Inside a block, you may put `{{index}}`, `{{caption}}`, `{{section_label}}`, and
///   one dummy Word image (`<w:drawing>...`) whose box size is preserved while maintaining aspect ratio.
pub fn render_docx(template_bytes: &[u8], ctx: &DocumentRenderContext) -> Result<Vec<u8>> {
    let reader = Cursor::new(template_bytes);
    let mut archive = ZipArchive::new(reader).context(pick("The template is not a valid .docx/ZIP file", "Template bukan file .docx/ZIP valid"))?;

    let mut entries = read_entries(&mut archive, MAX_ENTRY_BYTES, MAX_TOTAL_BYTES)?;

    let mut new_media: Vec<(String, Vec<u8>)> = Vec::new();
    let mut new_rels: Vec<(String, String)> = Vec::new();
    let mut next_img_num: usize = 1;
    let mut next_doc_pr_id: usize = 9000;

    // Build scalar replacements map (including creator metadata detected from Discord ID + whitelist)
    let mut scalars: BTreeMap<String, String> = ctx.fields.clone();
    scalars.insert("doc_name".into(), ctx.doc_name.clone());
    scalars.insert("doc_slug".into(), ctx.doc_slug.clone());
    scalars.insert("generated_at".into(), ctx.generated_at.clone());
    scalars.insert("generated_date".into(), ctx.generated_date.clone());
    scalars.insert("generated_time".into(), ctx.generated_time.clone());
    scalars.insert("generated_by".into(), ctx.generated_by.clone());
    scalars.insert("generated_by_name".into(), ctx.creator.display_name.clone());
    scalars.insert("generated_by_id".into(), ctx.creator.discord_id.clone());
    scalars.insert("generated_by_username".into(), ctx.creator.username.clone());
    scalars.insert("generated_by_role".into(), ctx.creator.role.clone());

    for (name, data) in &mut entries {
        if name == "word/document.xml" {
            let xml = String::from_utf8_lossy(data).to_string();
            let normalized = collapse_split_placeholders(&xml);
            let expanded = expand_photo_blocks(
                &normalized,
                ctx,
                &mut new_media,
                &mut new_rels,
                &mut next_img_num,
                &mut next_doc_pr_id,
            );
            let replaced = replace_scalars(&expanded, &scalars);
            *data = replaced.into_bytes();
        } else if name.starts_with("word/header") && name.ends_with(".xml")
            || name.starts_with("word/footer") && name.ends_with(".xml")
        {
            let xml = String::from_utf8_lossy(data).to_string();
            let normalized = collapse_split_placeholders(&xml);
            let replaced = replace_scalars(&normalized, &scalars);
            *data = replaced.into_bytes();
        }
    }

    // Update relationships and content types if we injected new images
    if !new_rels.is_empty() {
        let mut rels_found = false;
        let mut ct_found = false;
        for (name, data) in &mut entries {
            if name == "word/_rels/document.xml.rels" {
                rels_found = true;
                let mut rels_xml = String::from_utf8_lossy(data).to_string();
                let mut insert = String::new();
                for (rid, target) in &new_rels {
                    insert.push_str(&format!(
                        "<Relationship Id=\"{rid}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/image\" Target=\"{target}\"/>"
                    ));
                }
                if let Some(pos) = rels_xml.rfind("</Relationships>") {
                    rels_xml.insert_str(pos, &insert);
                }
                *data = rels_xml.into_bytes();
            } else if name == "[Content_Types].xml" {
                ct_found = true;
                let mut ct_xml = String::from_utf8_lossy(data).to_string();
                if !ct_xml.contains("Extension=\"jpg\"") && !ct_xml.contains("Extension=\"jpeg\"") {
                    if let Some(pos) = ct_xml.rfind("</Types>") {
                        ct_xml.insert_str(
                            pos,
                            "<Default Extension=\"jpg\" ContentType=\"image/jpeg\"/>",
                        );
                    }
                }
                *data = ct_xml.into_bytes();
            }
        }
        if !rels_found {
            tracing::warn!("word/_rels/document.xml.rels tidak ditemukan pada template .docx");
        }
        if !ct_found {
            tracing::warn!("[Content_Types].xml tidak ditemukan pada template .docx");
        }
    }

    // Write output ZIP (.docx)
    let mut out_buf = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut out_buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, data) in entries {
            writer.start_file(name, opts)?;
            writer.write_all(&data)?;
        }
        for (media_path, bytes) in new_media {
            writer.start_file(media_path, opts)?;
            writer.write_all(&bytes)?;
        }
        writer.finish()?;
    }

    Ok(out_buf.into_inner())
}

/// Word often splits `{{project_name}}` across adjacent `<w:t>` runs when edited manually.
/// This merges split runs inside a `<w:p>` whenever the paragraph contains `{{` and `}}`.
fn collapse_split_placeholders(xml: &str) -> String {
    let re_para = Regex::new(r"(?s)<w:p\b[^>]*>.*?</w:p>").expect("valid regex");
    let re_t = Regex::new(r"(?s)(<w:t(?:\s+[^>]*)?>)(.*?)(</w:t>)").expect("valid regex");

    re_para
        .replace_all(xml, |caps: &regex::Captures| {
            let para = &caps[0];
            if !para.contains('{') || !para.contains('}') {
                return para.to_string();
            }
            // Concatenate all <w:t> contents in this paragraph
            let mut joined = String::new();
            let mut spans: Vec<(usize, usize, usize, usize)> = Vec::new();
            for m in re_t.captures_iter(para) {
                let full = m.get(0).unwrap();
                let open = m.get(1).unwrap();
                let inner = m.get(2).unwrap();
                let start_joined = joined.len();
                joined.push_str(inner.as_str());
                let end_joined = joined.len();
                spans.push((full.start(), open.end(), inner.end(), end_joined - start_joined));
                let _ = start_joined;
            }
            if !joined.contains("{{") || !joined.contains("}}") || spans.len() <= 1 {
                return para.to_string();
            }
            // Only rewrite if a placeholder spans across run boundaries
            let has_split = !re_t
                .captures_iter(para)
                .any(|m| m.get(2).unwrap().as_str().contains("{{") && m.get(2).unwrap().as_str().contains("}}"))
                || para.matches("{{").count() > re_t.captures_iter(para).filter(|m| m.get(2).unwrap().as_str().contains("{{")).count();
            if !has_split {
                return para.to_string();
            }
            // Put entire joined text into the first <w:t> and blank the rest (simple, reliable for template tags)
            let mut idx = 0usize;
            re_t
                .replace_all(para, |t_caps: &regex::Captures| {
                    let out = if idx == 0 {
                        let open = if t_caps[1].contains("xml:space") {
                            t_caps[1].to_string()
                        } else {
                            "<w:t xml:space=\"preserve\">".to_string()
                        };
                        format!("{}{}{}", open, joined, &t_caps[3])
                    } else {
                        format!("{}{}", &t_caps[1], &t_caps[3])
                    };
                    idx += 1;
                    out
                })
                .to_string()
        })
        .to_string()
}

fn replace_scalars(xml: &str, scalars: &BTreeMap<String, String>) -> String {
    let mut out = xml.to_string();
    for (key, value) in scalars {
        let escaped = escape(value).into_owned();
        out = out.replace(&format!("{{{{{key}}}}}"), &escaped);
    }
    // Remove leftover unknown scalar placeholders like {{optional_field}} cleanly
    let re_leftover = Regex::new(r"\{\{[a-zA-Z0-9_]+\}\}").expect("valid regex");
    re_leftover.replace_all(&out, "").to_string()
}

fn expand_photo_blocks(
    xml: &str,
    ctx: &DocumentRenderContext,
    new_media: &mut Vec<(String, Vec<u8>)>,
    new_rels: &mut Vec<(String, String)>,
    next_img_num: &mut usize,
    next_doc_pr_id: &mut usize,
) -> String {
    let mut out = xml.to_string();

    // 1. Expand per-section blocks: {{#section:KEY}} ... {{/section:KEY}}
    loop {
        let Some((open_pos, key)) = find_next_section_marker(&out) else {
            break;
        };
        let open_tag = format!("{{{{#section:{key}}}}}");
        let close_tag = format!("{{{{/section:{key}}}}}");
        let Some((start, body_start)) = expand_marker_span(&out, open_pos, &open_tag) else {
            break;
        };
        let Some(rel_close) = out[body_start..].find(&close_tag) else {
            break;
        };
        let close_pos = body_start + rel_close;
        let Some((body_end, end)) = expand_marker_span(&out, close_pos, &close_tag) else {
            break;
        };
        let body = out[body_start..body_end].to_string();
        let matching: Vec<&RenderPhotoItem> = ctx
            .photos
            .iter()
            .filter(|p| p.section_key.as_deref() == Some(key.as_str()))
            .collect();
        let rendered = render_photo_loop(
            &body,
            &matching,
            new_media,
            new_rels,
            next_img_num,
            next_doc_pr_id,
        );
        out.replace_range(start..end, &rendered);
    }

    // 2. Expand global photo blocks: {{#photos}} ... {{/photos}}
    loop {
        let open_tag = "{{#photos}}";
        let close_tag = "{{/photos}}";
        let Some(open_pos) = out.find(open_tag) else {
            break;
        };
        let Some((start, body_start)) = expand_marker_span(&out, open_pos, open_tag) else {
            break;
        };
        let Some(rel_close) = out[body_start..].find(close_tag) else {
            break;
        };
        let close_pos = body_start + rel_close;
        let Some((body_end, end)) = expand_marker_span(&out, close_pos, close_tag) else {
            break;
        };
        let body = out[body_start..body_end].to_string();
        let all: Vec<&RenderPhotoItem> = ctx.photos.iter().collect();
        let rendered = render_photo_loop(
            &body,
            &all,
            new_media,
            new_rels,
            next_img_num,
            next_doc_pr_id,
        );
        out.replace_range(start..end, &rendered);
    }

    out
}

fn find_next_section_marker(xml: &str) -> Option<(usize, String)> {
    let prefix = "{{#section:";
    let pos = xml.find(prefix)?;
    let key_start = pos + prefix.len();
    let rel_end = xml[key_start..].find("}}")?;
    let key = xml[key_start..key_start + rel_end].trim();
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    Some((pos, key.to_string()))
}

/// If a template marker sits inside its own `<w:p>...</w:p>` paragraph (standard in Word),
/// expand the range to cover the entire paragraph so no empty/dangling XML tags remain.
fn expand_marker_span(xml: &str, marker_start: usize, marker: &str) -> Option<(usize, usize)> {
    let marker_end = marker_start + marker.len();
    if let Some(p_start) = xml[..marker_start].rfind("<w:p") {
        let after_p = xml.as_bytes().get(p_start + 4).copied();
        let valid_p_open = matches!(after_p, Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\n'));
        if valid_p_open && !xml[p_start..marker_start].contains("</w:p>") {
            if let Some(rel_end) = xml[marker_end..].find("</w:p>") {
                let p_end = marker_end + rel_end + "</w:p>".len();
                return Some((p_start, p_end));
            }
        }
    }
    Some((marker_start, marker_end))
}

fn render_photo_loop(
    body_template: &str,
    photos: &[&RenderPhotoItem],
    new_media: &mut Vec<(String, Vec<u8>)>,
    new_rels: &mut Vec<(String, String)>,
    next_img_num: &mut usize,
    next_doc_pr_id: &mut usize,
) -> String {
    let re_blip = Regex::new(r#"r:embed="[^"]+""#).expect("valid regex");
    let re_doc_pr = Regex::new(r#"(<wp:docPr\b[^>]*\bid=")\d+(")"#).expect("valid regex");
    let re_c_nv_pr = Regex::new(r#"(<pic:cNvPr\b[^>]*\bid=")\d+(")"#).expect("valid regex");
    let re_wp_ext = Regex::new(r#"<wp:extent\s+cx="(\d+)"\s+cy="(\d+)"\s*/>"#).expect("valid regex");
    let re_a_ext = Regex::new(r#"<a:ext\s+cx="(\d+)"\s+cy="(\d+)"\s*/>"#).expect("valid regex");

    let mut result = String::new();
    for photo in photos {
        let img_num = *next_img_num;
        *next_img_num += 1;
        let doc_pr_id = *next_doc_pr_id;
        *next_doc_pr_id += 1;

        let rid = format!("rIdBot{img_num}");
        let rel_target = format!("media/bot_img_{img_num}.jpg");
        let zip_path = format!("word/{rel_target}");
        new_media.push((zip_path, photo.image.jpeg_bytes.clone()));
        new_rels.push((rid.clone(), rel_target));

        let mut chunk = body_template.to_string();
        chunk = chunk.replace("{{index}}", &photo.index.to_string());
        chunk = chunk.replace("{{caption}}", &escape(&photo.caption));
        chunk = chunk.replace("{{section_label}}", &escape(&photo.section_label));

        // Replace dummy image relationship with injected photo relationship
        chunk = re_blip
            .replace(&chunk, format!("r:embed=\"{rid}\""))
            .to_string();
        // Ensure unique drawing IDs so Word opens cleanly without repair warning
        chunk = re_doc_pr
            .replace(&chunk, format!("${{1}}{doc_pr_id}${{2}}"))
            .to_string();
        chunk = re_c_nv_pr
            .replace(&chunk, format!("${{1}}{doc_pr_id}${{2}}"))
            .to_string();

        // Preserve image aspect ratio within template bounding box
        if let Some(caps) = re_wp_ext.captures(&chunk) {
            let box_w: f64 = caps[1].parse().unwrap_or(5_400_000.0);
            let box_h: f64 = caps[2].parse().unwrap_or(3_600_000.0);
            let (fit_w, fit_h) = fit_emu(photo.image.width, photo.image.height, box_w, box_h);
            chunk = re_wp_ext
                .replace(&chunk, format!("<wp:extent cx=\"{fit_w}\" cy=\"{fit_h}\"/>"))
                .to_string();
            chunk = re_a_ext
                .replace(&chunk, format!("<a:ext cx=\"{fit_w}\" cy=\"{fit_h}\"/>"))
                .to_string();
        }

        result.push_str(&chunk);
    }
    result
}

fn fit_emu(img_w: u32, img_h: u32, box_w: f64, box_h: f64) -> (u64, u64) {
    if img_w == 0 || img_h == 0 {
        return (box_w.round() as u64, box_h.round() as u64);
    }
    let scale = (box_w / img_w as f64).min(box_h / img_h as f64);
    let w = (img_w as f64 * scale).round().max(1.0) as u64;
    let h = (img_h as f64 * scale).round().max(1.0) as u64;
    (w, h)
}

/// Build a valid, cleanly formatted starter `.docx` template for D2P (and general documents).
/// Admins can download this file, open/customize it in Microsoft Word or Google Docs, and re-upload it.
pub fn build_starter_docx() -> Result<Vec<u8>> {
    let placeholder = make_placeholder_jpeg(800, 480)?;

    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="jpg" ContentType="image/jpeg"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdPlaceholder" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/placeholder.jpg"/>
</Relationships>"#;

    // Minimal clean Word template: pure white A4 page with stacked images (3 fit per page).
    // 17.8 cm width x 8.2 cm height bounding box in EMUs (1 cm = 360000 EMU).
    let document_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
  <w:body>
    <w:p><w:r><w:t>{{#photos}}</w:t></w:r></w:p>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="200"/><w:jc w:val="center"/></w:pPr>
      <w:r>
        <w:drawing>
          <wp:inline distT="0" distB="0" distL="0" distR="0">
            <wp:extent cx="6408000" cy="2952000"/>
            <wp:docPr id="1" name="Placeholder"/>
            <wp:cNvGraphicFramePr/>
            <a:graphic>
              <a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
                <pic:pic>
                  <pic:nvPicPr>
                    <pic:cNvPr id="1" name="placeholder.jpg"/>
                    <pic:cNvPicPr/>
                  </pic:nvPicPr>
                  <pic:blipFill>
                    <a:blip r:embed="rIdPlaceholder"/>
                    <a:stretch><a:fillRect/></a:stretch>
                  </pic:blipFill>
                  <pic:spPr>
                    <a:xfrm><a:off x="0" y="0"/><a:ext cx="6408000" cy="2952000"/></a:xfrm>
                    <a:prstGeom prst="rect"><a:avLst/></a:prstGeom>
                  </pic:spPr>
                </pic:pic>
              </a:graphicData>
            </a:graphic>
          </wp:inline>
        </w:drawing>
      </w:r>
    </w:p>
    <w:p><w:r><w:t>{{/photos}}</w:t></w:r></w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="907" w:right="907" w:bottom="907" w:left="907"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

    let mut buf = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer.start_file("[Content_Types].xml", opts)?;
        writer.write_all(content_types.as_bytes())?;
        writer.start_file("_rels/.rels", opts)?;
        writer.write_all(root_rels.as_bytes())?;
        writer.start_file("word/document.xml", opts)?;
        writer.write_all(document_xml.as_bytes())?;
        writer.start_file("word/_rels/document.xml.rels", opts)?;
        writer.write_all(doc_rels.as_bytes())?;
        writer.start_file("word/media/placeholder.jpg", opts)?;
        writer.write_all(&placeholder)?;
        writer.finish()?;
    }

    Ok(buf.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::image_proc::ProcessedImage;

    #[test]
    fn builds_and_renders_starter_docx_with_multiple_photos() {
        let starter = build_starter_docx().unwrap();
        let img1 = make_placeholder_jpeg(1000, 500).unwrap();
        let img2 = make_placeholder_jpeg(600, 800).unwrap();

        let mut fields = BTreeMap::new();
        fields.insert("project_name".into(), "Payment & Billing <v2>".into());
        fields.insert("release_version".into(), "CR-2026-01".into());
        fields.insert("pic_name".into(), "Ani".into());

        let ctx = DocumentRenderContext {
            doc_name: "D2P (Document to Production)".into(),
            doc_slug: "d2p".into(),
            generated_at: "19/12/2026 14:00 WIB".into(),
            generated_date: "19/12/2026".into(),
            generated_time: "14:00".into(),
            generated_by: "Ani Wijaya".into(),
            creator: crate::services::typst_gen::CreatorInfo {
                discord_id: "123456789".into(),
                display_name: "Ani Wijaya".into(),
                username: "ani".into(),
                role: "user".into(),
            },
            fields,
            field_list: vec![],
            photos: vec![
                RenderPhotoItem {
                    index: 1,
                    section_key: Some("pre_check".into()),
                    section_label: "Pre-Check".into(),
                    caption: "Hasil Test OK".into(),
                    image: ProcessedImage {
                        jpeg_bytes: img1,
                        width: 1000,
                        height: 500,
                    },
                },
                RenderPhotoItem {
                    index: 2,
                    section_key: Some("approval".into()),
                    section_label: "Approval".into(),
                    caption: "Approved by TL".into(),
                    image: ProcessedImage {
                        jpeg_bytes: img2,
                        width: 600,
                        height: 800,
                    },
                },
            ],
            sections: vec![],
        };

        let out = render_docx(&starter, &ctx).unwrap();
        let mut zip = ZipArchive::new(Cursor::new(out)).unwrap();
        let mut doc_xml = String::new();
        zip.by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut doc_xml)
            .unwrap();

        assert!(!doc_xml.contains("{{#photos}}"));
        assert!(!doc_xml.contains("{{project_name}}"));
        assert!(doc_xml.contains("rIdBot1"));
        assert!(doc_xml.contains("rIdBot2"));
        assert!(zip.by_name("word/media/bot_img_1.jpg").is_ok());
        assert!(zip.by_name("word/media/bot_img_2.jpg").is_ok());
    }

    #[test]
    fn replaces_escaped_scalars_and_captions_in_custom_docx_template() {
        let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;
        let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
        let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;
        let document_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>{{project_name}}</w:t></w:r></w:p>
    <w:p><w:r><w:t>PIC: {{generated_by}} ({{generated_by_id}})</w:t></w:r></w:p>
    <w:p><w:r><w:t>{{#photos}}</w:t></w:r></w:p>
    <w:p><w:r><w:t>{{index}}: {{caption}}</w:t></w:r></w:p>
    <w:p><w:r><w:t>{{/photos}}</w:t></w:r></w:p>
  </w:body>
</w:document>"#;

        let mut buf = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            writer.start_file("[Content_Types].xml", opts).unwrap();
            writer.write_all(content_types.as_bytes()).unwrap();
            writer.start_file("_rels/.rels", opts).unwrap();
            writer.write_all(root_rels.as_bytes()).unwrap();
            writer.start_file("word/document.xml", opts).unwrap();
            writer.write_all(document_xml.as_bytes()).unwrap();
            writer.start_file("word/_rels/document.xml.rels", opts).unwrap();
            writer.write_all(doc_rels.as_bytes()).unwrap();
            writer.finish().unwrap();
        }

        let mut fields = BTreeMap::new();
        fields.insert("project_name".into(), "Payment & Billing <v2>".into());
        let ctx = DocumentRenderContext {
            doc_name: "Custom Doc".into(),
            doc_slug: "custom".into(),
            generated_at: "19/12/2026 14:00 WIB".into(),
            generated_date: "19/12/2026".into(),
            generated_time: "14:00".into(),
            generated_by: "Budi Santoso".into(),
            creator: crate::services::typst_gen::CreatorInfo {
                discord_id: "809545341077946398".into(),
                display_name: "Budi Santoso".into(),
                username: "budi".into(),
                role: "admin".into(),
            },
            fields,
            field_list: vec![],
            photos: vec![RenderPhotoItem {
                index: 1,
                section_key: None,
                section_label: "Lampiran".into(),
                caption: "Approved by TL".into(),
                image: ProcessedImage {
                    jpeg_bytes: make_placeholder_jpeg(100, 100).unwrap(),
                    width: 100,
                    height: 100,
                },
            }],
            sections: vec![],
        };

        let out = render_docx(&buf.into_inner(), &ctx).unwrap();
        let mut zip = ZipArchive::new(Cursor::new(out)).unwrap();
        let mut rendered = String::new();
        zip.by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut rendered)
            .unwrap();
        assert!(rendered.contains("Payment &amp; Billing &lt;v2&gt;"));
        assert!(rendered.contains("PIC: Budi Santoso (809545341077946398)"));
        assert!(rendered.contains("1: Approved by TL"));
    }

    fn zip_with(entries: &[(&str, usize)]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for (name, size) in entries {
                writer.start_file(*name, opts).unwrap();
                writer.write_all(&vec![b' '; *size]).unwrap();
            }
            writer.finish().unwrap();
        }
        buf.into_inner()
    }

    fn empty_ctx() -> DocumentRenderContext {
        DocumentRenderContext {
            doc_name: "X".into(),
            doc_slug: "x".into(),
            generated_at: String::new(),
            generated_date: String::new(),
            generated_time: String::new(),
            generated_by: String::new(),
            creator: Default::default(),
            fields: BTreeMap::new(),
            field_list: vec![],
            photos: vec![],
            sections: vec![],
        }
    }

    #[test]
    fn rejects_entry_that_unpacks_past_the_limit() {
        // Compresses to a few KB but unpacks to just over 20 MB.
        let bomb = zip_with(&[("word/document.xml", MAX_ENTRY_BYTES as usize + 1)]);
        assert!(bomb.len() < 1024 * 1024, "{}", bomb.len());
        let err = render_docx(&bomb, &empty_ctx()).unwrap_err().to_string();
        assert!(err.contains("word/document.xml") && err.contains("20 MB"), "{err}");
    }

    #[test]
    fn entry_limits_count_each_entry_and_the_total() {
        let fits = zip_with(&[("a.xml", 10), ("b.xml", 10)]);
        let mut archive = ZipArchive::new(Cursor::new(fits.as_slice())).unwrap();
        let entries = read_entries(&mut archive, 10, 20).unwrap();
        assert_eq!(entries.len(), 2);

        let one_big = zip_with(&[("a.xml", 11)]);
        let mut archive = ZipArchive::new(Cursor::new(one_big.as_slice())).unwrap();
        let err = read_entries(&mut archive, 10, 100).unwrap_err().to_string();
        assert!(err.contains("a.xml"), "{err}");

        let too_many = zip_with(&[("a.xml", 10), ("b.xml", 10), ("c.xml", 1)]);
        let mut archive = ZipArchive::new(Cursor::new(too_many.as_slice())).unwrap();
        let err = read_entries(&mut archive, 10, 20).unwrap_err().to_string();
        assert!(err.contains("total") || err.contains("seluruh"), "{err}");
    }
}
