use std::collections::{BTreeMap, HashSet};

use regex::Regex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::lang::{pick, tr};
use crate::domain::clock::DocTimestamp;

/// Pola nama file bawaan kalau schema tidak menentukan `filename_template`.
pub const DEFAULT_FILENAME_TEMPLATE: &str = "{slug}-{tanggal}-{jam}";

/// Placeholder bawaan nama file; tidak boleh dipakai sebagai kunci isian.
pub const RESERVED_FIELD_KEYS: &[&str] = &[
    "slug",
    "versi",
    "template",
    "tanggal",
    "jam",
    "pembuat",
    "username",
    "date",
    "date_only",
];

/// Placeholder lama yang masih diisi `doc_service` dari data pembuat, jadi tetap dianggap dikenal
/// oleh validasi pola nama file. Bukan kunci terlarang: isian dengan nama ini menimpa nilainya.
pub const LEGACY_FILENAME_PLACEHOLDERS: &[&str] = &["generated_by", "author", "discord_id"];

/// Nilai placeholder nama file yang tidak berasal dari isian dokumen.
#[derive(Debug, Clone, Copy)]
pub struct FilenameVars<'a> {
    pub slug: &'a str,
    pub versi: i32,
    pub template: &'a str,
    pub ts: &'a DocTimestamp,
    pub pembuat: &'a str,
    pub username: &'a str,
}

#[derive(Debug, Error)]
pub enum SchemaError {
    #[error("{what}: {0}", what = pick("The schema is not valid", "Schema tidak valid"))]
    Invalid(String),
    #[error("{what}: {0}", what = pick("Could not read the JSON schema", "Gagal memparsing JSON schema"))]
    Json(#[from] serde_json::Error),
    #[error("{what}: {0}", what = pick("Could not read the YAML schema", "Gagal memparsing YAML schema"))]
    Yaml(#[from] yaml_serde::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    Pdf,
    Docx,
}

impl OutputFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Docx => "docx",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "docx" | "word" => Self::Docx,
            _ => Self::Pdf,
        }
    }

    pub fn template_format(&self) -> &'static str {
        match self {
            Self::Pdf => "typst",
            Self::Docx => "docx",
        }
    }

    pub fn extension(&self) -> &'static str {
        self.as_str()
    }

    pub fn mime_type(&self) -> &'static str {
        match self {
            Self::Pdf => "application/pdf",
            Self::Docx => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputMode {
    Free,
    Guided,
}

impl InputMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Guided => "guided",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "free" => Self::Free,
            _ => Self::Guided,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldDef {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub placeholder: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhotoSectionDef {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub min_photos: usize,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageRules {
    #[serde(default = "default_max_width")]
    pub max_width_px: u32,
    #[serde(default = "default_jpeg_quality")]
    pub jpeg_quality: u8,
    #[serde(default = "default_max_photos")]
    pub max_photos_per_doc: usize,
}

fn default_max_width() -> u32 {
    1280
}
fn default_jpeg_quality() -> u8 {
    82
}
fn default_max_photos() -> usize {
    30
}

impl Default for ImageRules {
    fn default() -> Self {
        Self {
            max_width_px: default_max_width(),
            jpeg_quality: default_jpeg_quality(),
            max_photos_per_doc: default_max_photos(),
        }
    }
}

/// Complete schema definition for any document type (stored in `doc_types.schema_json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocSchema {
    #[serde(default)]
    pub fields: Vec<FieldDef>,
    #[serde(default)]
    pub photo_sections: Vec<PhotoSectionDef>,
    #[serde(default)]
    pub image_rules: ImageRules,
    #[serde(default)]
    pub filename_template: Option<String>,
}

/// Full portable document package used for YAML/JSON upload via Web Admin or Bot Admin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortableDocConfig {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "default_output_format")]
    pub output_format: OutputFormat,
    #[serde(default = "default_input_mode")]
    pub input_mode: InputMode,
    #[serde(flatten)]
    pub schema: DocSchema,
}

fn default_output_format() -> OutputFormat {
    OutputFormat::Pdf
}
fn default_input_mode() -> InputMode {
    InputMode::Guided
}

impl DocSchema {
    /// Load a stored schema (`doc_types.schema_json`). Only structural rules apply, so a schema
    /// saved before a save-only rule existed still loads and generates.
    pub fn from_json(s: &str) -> Result<Self, SchemaError> {
        let schema: Self = serde_json::from_str(s)?;
        schema.validate()?;
        Ok(schema)
    }

    /// Parse schema text an admin is about to save (JSON or YAML), with the save-only rules of
    /// [`Self::validate_for_save`].
    pub fn from_json_or_yaml(s: &str) -> Result<Self, SchemaError> {
        let trimmed = s.trim();
        let schema: Self = if trimmed.starts_with('{') {
            serde_json::from_str(trimmed)?
        } else {
            yaml_serde::from_str(trimmed)?
        };
        schema.validate_for_save()?;
        Ok(schema)
    }

    pub fn to_json_pretty(&self) -> Result<String, SchemaError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Rules for saving a schema: [`Self::validate`] plus no field key may be one of
    /// [`RESERVED_FIELD_KEYS`].
    pub fn validate_for_save(&self) -> Result<(), SchemaError> {
        self.validate()?;
        if let Some(f) = self
            .fields
            .iter()
            .find(|f| RESERVED_FIELD_KEYS.contains(&f.key.as_str()))
        {
            return Err(SchemaError::Invalid(tr!("Field key \"{0}\" is used by a built-in file name placeholder. Use another name, for example \"{0}_work\".", "Kunci isian \"{0}\" dipakai untuk placeholder bawaan nama file. \
                 Pakai nama lain, misalnya \"{0}_kerja\".",
                f.key
            )));
        }
        Ok(())
    }

    /// Structural rules, checked both when saving and when loading a stored schema.
    pub fn validate(&self) -> Result<(), SchemaError> {
        let mut field_keys = HashSet::new();
        for f in &self.fields {
            validate_key(&f.key, "field")?;
            if f.label.trim().is_empty() {
                return Err(SchemaError::Invalid(tr!("The label of field '{}' can't be empty", "Label untuk field '{}' tidak boleh kosong",
                    f.key
                )));
            }
            if !field_keys.insert(f.key.as_str()) {
                return Err(SchemaError::Invalid(tr!("Duplicate field key: '{}'", "Duplikat key field: '{}'",
                    f.key
                )));
            }
        }

        let mut section_keys = HashSet::new();
        for s in &self.photo_sections {
            validate_key(&s.key, "photo_section")?;
            if s.label.trim().is_empty() {
                return Err(SchemaError::Invalid(tr!("The label of photo section '{}' can't be empty", "Label untuk section foto '{}' tidak boleh kosong",
                    s.key
                )));
            }
            if !section_keys.insert(s.key.as_str()) {
                return Err(SchemaError::Invalid(tr!("Duplicate photo section key: '{}'", "Duplikat key section foto: '{}'",
                    s.key
                )));
            }
        }

        if self.image_rules.max_width_px < 200 || self.image_rules.max_width_px > 4096 {
            return Err(SchemaError::Invalid(
                pick("max_width_px must be between 200 and 4096", "max_width_px harus antara 200 dan 4096").into(),
            ));
        }
        if self.image_rules.jpeg_quality < 30 || self.image_rules.jpeg_quality > 100 {
            return Err(SchemaError::Invalid(
                pick("jpeg_quality must be between 30 and 100", "jpeg_quality harus antara 30 dan 100").into(),
            ));
        }
        if self.image_rules.max_photos_per_doc == 0 || self.image_rules.max_photos_per_doc > 100 {
            return Err(SchemaError::Invalid(
                pick("max_photos_per_doc must be between 1 and 100", "max_photos_per_doc harus antara 1 dan 100").into(),
            ));
        }

        Ok(())
    }

    pub fn find_field(&self, key: &str) -> Option<&FieldDef> {
        self.fields.iter().find(|f| f.key == key)
    }

    pub fn find_section(&self, key: &str) -> Option<&PhotoSectionDef> {
        self.photo_sections.iter().find(|s| s.key == key)
    }

    /// Placeholders in a filename `pattern` that are neither built-ins ([`RESERVED_FIELD_KEYS`])
    /// nor this schema's field keys, without duplicates, in order of first appearance.
    pub fn unknown_filename_placeholders(&self, pattern: &str) -> Vec<String> {
        let re_placeholder = Regex::new(r"\{([a-zA-Z0-9_-]+)\}").expect("valid regex");
        let mut unknown: Vec<String> = Vec::new();
        for caps in re_placeholder.captures_iter(pattern) {
            let name = &caps[1];
            let known = RESERVED_FIELD_KEYS.contains(&name)
                || LEGACY_FILENAME_PLACEHOLDERS.contains(&name)
                || self.find_field(name).is_some();
            if !known && !unknown.iter().any(|u| u == name) {
                unknown.push(name.to_string());
            }
        }
        unknown
    }

    /// Build a safe output filename from `filename_template` (default `{slug}-{tanggal}-{jam}`).
    ///
    /// Placeholder: `{slug}` `{versi}` `{template}` `{tanggal}` `{jam}` `{pembuat}`
    /// `{username}`, `{date}` lama (= `{tanggal}-{jam}`), `{date_only}` lama (= `{tanggal}`),
    /// plus kunci isian dokumen. Diganti sekali jalan: nilai hasil substitusi tidak diekspansi lagi.
    pub fn render_filename(
        &self,
        vars: &FilenameVars,
        fields: &BTreeMap<String, String>,
        ext: &str,
    ) -> String {
        let tpl = self
            .filename_template
            .as_deref()
            .unwrap_or(DEFAULT_FILENAME_TEMPLATE);
        let date_str = format!("{}-{}", vars.ts.date_file, vars.ts.time_file);
        let versi = vars.versi.to_string();
        let re_placeholder = Regex::new(r"\{([a-zA-Z0-9_-]+)\}").expect("valid regex");
        let out = re_placeholder.replace_all(tpl, |caps: &regex::Captures| {
            let name = &caps[1];
            let builtin = match name {
                "slug" => Some(vars.slug),
                "versi" => Some(versi.as_str()),
                "template" => Some(vars.template),
                "tanggal" | "date_only" => Some(vars.ts.date_file.as_str()),
                "jam" => Some(vars.ts.time_file.as_str()),
                "pembuat" => Some(vars.pembuat),
                "username" => Some(vars.username),
                "date" => Some(date_str.as_str()),
                _ => None,
            };
            builtin
                .or_else(|| fields.get(name).map(String::as_str))
                .unwrap_or("")
                .to_string()
        });

        // Pola yang ditulis dengan spasi menghasilkan nama dengan spasi ("Capture D2P 22-12-2026");
        // pola lama tanpa spasi tetap memakai "-". Nama utama dan cadangan lewat sanitasi yang sama:
        // slug bisa belum tervalidasi (misalnya dari adaptor platform lain).
        let base = clean_filename(&out, tpl.trim().contains(' '));
        let final_base = if base.is_empty() {
            clean_filename(&format!("{}-{date_str}", vars.slug), false)
        } else {
            base
        };
        format!("{final_base}.{ext}")
    }
}

/// Longest file name without its extension.
pub const MAX_FILENAME_CHARS: usize = 120;

/// `raw` with only letters, digits, `-`, `_` and (with `spaces`) single spaces. Separators left
/// around an empty placeholder disappear. `filename_js.html` does the same for the live example.
fn clean_filename(raw: &str, spaces: bool) -> String {
    let safe: String = raw
        .chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() || c == '-' || c == '_' => c,
            c if spaces && c.is_whitespace() => ' ',
            _ => '-',
        })
        .collect();
    let dashes = Regex::new(r"-+").expect("valid regex");
    let safe = dashes.replace_all(&safe, "-");
    let mut words: Vec<&str> = Vec::new();
    for word in safe.split(' ') {
        // A lone "-" separates parts; one next to nothing, or to another "-", has lost its part.
        let word = if word == "-" { word } else { word.trim_matches('-') };
        let lost = word == "-" && words.last().is_none_or(|last| *last == "-");
        if !word.is_empty() && !lost {
            words.push(word);
        }
    }
    if words.last() == Some(&"-") {
        words.pop();
    }
    let joined = words.join(" ");
    // Semua karakter ASCII di sini, jadi potong per byte aman.
    joined[..joined.len().min(MAX_FILENAME_CHARS)]
        .trim_end_matches(['-', '_', ' '])
        .to_string()
}

impl FieldDef {
    /// An answer to show in examples: the placeholder without "Contoh:", else the label.
    pub fn sample(&self) -> String {
        let hint = self.placeholder.as_deref().unwrap_or_default().trim();
        let example = ["Contoh:", "contoh:", "Example:", "example:"]
            .iter()
            .find_map(|start| hint.strip_prefix(start))
            .unwrap_or(hint)
            .trim();
        if example.is_empty() { self.label.clone() } else { example.to_string() }
    }
}

impl PortableDocConfig {
    /// Parse a full portable config to save (seeder, admin, `/admin_upload_schema`), with the
    /// save-only schema rules.
    pub fn from_json_or_yaml(s: &str) -> Result<Self, SchemaError> {
        let trimmed = s.trim();
        let cfg: Self = if trimmed.starts_with('{') {
            serde_json::from_str(trimmed)?
        } else {
            yaml_serde::from_str(trimmed)?
        };
        validate_key(&cfg.slug, "slug")?;
        if cfg.name.trim().is_empty() {
            return Err(SchemaError::Invalid(pick("name can't be empty", "name tidak boleh kosong").into()));
        }
        cfg.schema.validate_for_save()?;
        Ok(cfg)
    }
}

pub fn validate_key(key: &str, kind: &str) -> Result<(), SchemaError> {
    if key.is_empty() || key.len() > 64 {
        return Err(SchemaError::Invalid(tr!("Key {kind} '{key}' must be 1-64 characters", "Key {kind} '{key}' harus 1-64 karakter"
        )));
    }
    if !key
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err(SchemaError::Invalid(tr!("Key {kind} '{key}' may only contain lowercase letters, digits, '_', or '-'", "Key {kind} '{key}' hanya boleh huruf kecil, angka, '_', atau '-'"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::clock::wib_timestamp;

    #[test]
    fn parses_yaml_portable_config() {
        let yaml = r#"
slug: d2p
name: "D2P (Document to Production)"
output_format: pdf
input_mode: guided
filename_template: "{slug}-{project_name}-{date}"
fields:
  - key: project_name
    label: "Nama Project"
    required: true
photo_sections:
  - key: pre_check
    label: "Pre-Check"
    min_photos: 1
"#;
        let cfg = PortableDocConfig::from_json_or_yaml(yaml).unwrap();
        assert_eq!(cfg.slug, "d2p");
        assert_eq!(cfg.output_format, OutputFormat::Pdf);
        assert_eq!(cfg.input_mode, InputMode::Guided);
        assert_eq!(cfg.schema.fields.len(), 1);
        assert_eq!(cfg.schema.photo_sections.len(), 1);
    }

    #[test]
    fn rejects_duplicate_field_keys() {
        let json = r#"{
            "fields": [
                {"key": "pic", "label": "PIC 1"},
                {"key": "pic", "label": "PIC 2"}
            ]
        }"#;
        assert!(DocSchema::from_json(json).is_err());
    }

    #[test]
    fn sanitizes_output_filename() {
        let schema = DocSchema {
            filename_template: Some("{slug}-{project_name}-{missing}".into()),
            ..Default::default()
        };
        let mut fields = BTreeMap::new();
        fields.insert("project_name".into(), "Billing API / v2.1!".into());
        let ts = sample_ts();
        let name = schema.render_filename(&sample_vars("d2p", &ts), &fields, "pdf");
        assert_eq!(name, "d2p-Billing-API-v2-1.pdf");

        let long = DocSchema {
            filename_template: Some("{project_name}".into()),
            ..Default::default()
        };
        let mut fields = BTreeMap::new();
        fields.insert("project_name".into(), format!("{}_-x", "a".repeat(118)));
        let name = long.render_filename(&sample_vars("d2p", &ts), &fields, "pdf");
        assert_eq!(name, format!("{}.pdf", "a".repeat(118)));

        fields.insert("project_name".into(), "___".into());
        let name = long.render_filename(&sample_vars("d2p", &ts), &fields, "pdf");
        assert_eq!(name, "d2p-21-12-2026-14-19.pdf");
    }

    #[test]
    fn reserved_field_keys_are_rejected() {
        for key in [
            "slug",
            "versi",
            "template",
            "tanggal",
            "jam",
            "pembuat",
            "username",
            "date",
            "date_only",
        ] {
            let json = format!(r#"{{"fields": [{{"key": "{key}", "label": "X"}}]}}"#);
            let err = DocSchema::from_json_or_yaml(&json).unwrap_err().to_string();
            assert!(
                err.contains(&format!(
                    "Kunci isian \"{key}\" dipakai untuk placeholder bawaan"
                )),
                "{key}: {err}"
            );
        }
        let ok = r#"{"fields": [{"key": "tanggal_kerja", "label": "Tanggal Kerja"}]}"#;
        assert!(DocSchema::from_json_or_yaml(ok).is_ok());
    }

    #[test]
    fn reserved_key_only_blocks_saving() {
        // A schema stored before the rule existed still loads for generation.
        let stored = r#"{"fields": [{"key": "tanggal", "label": "Tanggal"}]}"#;
        let schema = DocSchema::from_json(stored).expect("stored schema loads");
        assert!(schema.validate().is_ok());
        assert!(schema.validate_for_save().is_err());

        // Every input path that saves a schema rejects it.
        assert!(DocSchema::from_json_or_yaml(stored).is_err());
        assert!(DocSchema::from_json_or_yaml("fields:\n  - key: tanggal\n    label: T\n").is_err());
        let portable = "slug: x\nname: X\nfields:\n  - key: tanggal\n    label: T\n";
        assert!(PortableDocConfig::from_json_or_yaml(portable).is_err());

        // Structural rules still apply when loading.
        let dup = r#"{"fields": [{"key": "a", "label": "A"}, {"key": "a", "label": "B"}]}"#;
        assert!(DocSchema::from_json(dup).is_err());
    }

    #[test]
    fn placeholder_values_are_not_reexpanded() {
        let ts = sample_ts();
        let schema = DocSchema {
            filename_template: Some("{pembuat}-{catatan}".into()),
            ..Default::default()
        };
        let mut fields = BTreeMap::new();
        fields.insert("catatan".into(), "{jam}".into());
        let vars = FilenameVars {
            pembuat: "{date}",
            ..sample_vars("d2p", &ts)
        };
        assert_eq!(
            schema.render_filename(&vars, &fields, "pdf"),
            "date-jam.pdf"
        );
    }

    fn sample_ts() -> DocTimestamp {
        use chrono::TimeZone;
        let utc = chrono::Utc.with_ymd_and_hms(2026, 12, 21, 7, 19, 0);
        wib_timestamp(utc.unwrap())
    }

    fn sample_vars<'a>(slug: &'a str, ts: &'a DocTimestamp) -> FilenameVars<'a> {
        FilenameVars {
            slug,
            versi: 1,
            template: "d2p_starter.typ",
            ts,
            pembuat: "Ardi Noan",
            username: "ardi",
        }
    }

    #[test]
    fn filename_placeholders_render() {
        let ts = sample_ts();
        let fields = BTreeMap::new();

        let schema = DocSchema {
            filename_template: Some("{slug}-v{versi}-{template}-{tanggal}-{jam}-{pembuat}".into()),
            ..Default::default()
        };
        let vars = FilenameVars {
            slug: "d2p-v2",
            versi: 2,
            template: "Nama + tanggal",
            ts: &ts,
            pembuat: "Ardi Noan",
            username: "ardi",
        };
        assert_eq!(
            schema.render_filename(&vars, &fields, "pdf"),
            "d2p-v2-v2-Nama-tanggal-21-12-2026-14-19-Ardi-Noan.pdf"
        );

        let legacy = DocSchema {
            filename_template: Some("{date}".into()),
            ..Default::default()
        };
        assert_eq!(
            legacy.render_filename(&sample_vars("d2p", &ts), &fields, "pdf"),
            "21-12-2026-14-19.pdf"
        );

        let date_only = DocSchema {
            filename_template: Some("{slug}-{date_only}".into()),
            ..Default::default()
        };
        assert_eq!(
            date_only.render_filename(&sample_vars("d2p", &ts), &fields, "pdf"),
            "d2p-21-12-2026.pdf"
        );

        let user = DocSchema {
            filename_template: Some("{username}-{date}".into()),
            ..Default::default()
        };
        assert_eq!(
            user.render_filename(&sample_vars("d2p", &ts), &fields, "pdf"),
            "ardi-21-12-2026-14-19.pdf"
        );

        let default = DocSchema::default();
        assert_eq!(
            default.render_filename(&sample_vars("d2p", &ts), &fields, "pdf"),
            "d2p-21-12-2026-14-19.pdf"
        );
    }

    #[test]
    fn unknown_filename_placeholders_lists_only_unknown() {
        let schema = DocSchema {
            fields: vec![FieldDef {
                key: "project_name".into(),
                label: "Nama Project".into(),
                required: false,
                placeholder: None,
            }],
            ..Default::default()
        };
        assert!(
            schema
                .unknown_filename_placeholders(
                    "{slug}-{versi}-{template}-{tanggal}-{jam}-{pembuat}-{username}-{date}-{date_only}-{project_name}"
                )
                .is_empty()
        );
        assert_eq!(
            schema.unknown_filename_placeholders("{slug}-{tangal}-{x}-{tangal}"),
            vec!["tangal".to_string(), "x".to_string()]
        );
    }

    #[test]
    fn legacy_creator_placeholders_are_known() {
        // doc_service still fills these for patterns saved before the new placeholders existed.
        let schema = DocSchema::default();
        assert!(
            schema
                .unknown_filename_placeholders("{slug}-{generated_by}-{author}-{discord_id}-{date}")
                .is_empty()
        );
    }

    #[test]
    fn a_pattern_with_spaces_gives_a_name_with_spaces() {
        let ts = sample_ts();
        let name = |pattern: &str, aplikasi: &str| {
            let schema = DocSchema { filename_template: Some(pattern.into()), ..Default::default() };
            let fields = BTreeMap::from([("aplikasi".to_string(), aplikasi.to_string())]);
            schema.render_filename(&sample_vars("d2p-v3", &ts), &fields, "pdf")
        };
        let pattern = "Capture D2P {tanggal} {aplikasi}";
        assert_eq!(
            name(pattern, "Billing Payment src/payment"),
            "Capture D2P 21-12-2026 Billing Payment src-payment.pdf"
        );
        assert_eq!(name(pattern, ""), "Capture D2P 21-12-2026.pdf");
        assert_eq!(name(pattern, "../..\\a:b*\n\"c\""), "Capture D2P 21-12-2026 a-b c.pdf");
        assert_eq!(name("D2P - {aplikasi} - {tanggal}", ""), "D2P - 21-12-2026.pdf");
        // Without a space in the pattern, nothing changes for older patterns.
        assert_eq!(name("D2P_{aplikasi}_{tanggal}", "Billing API"), "D2P_Billing-API_21-12-2026.pdf");
        assert!(name(pattern, &"x".repeat(300)).len() <= MAX_FILENAME_CHARS + 4);
    }

    #[test]
    fn a_field_sample_leaves_out_the_word_example() {
        let field = |hint: Option<&str>| FieldDef {
            key: "a".into(),
            label: "Aplikasi".into(),
            required: false,
            placeholder: hint.map(Into::into),
        };
        assert_eq!(field(Some("Contoh: Billing API")).sample(), "Billing API");
        assert_eq!(field(Some("Billing")).sample(), "Billing");
        assert_eq!(field(Some("Contoh:")).sample(), "Aplikasi");
        assert_eq!(field(None).sample(), "Aplikasi");
    }

    #[test]
    fn empty_filename_fallback_is_sanitised() {
        let ts = sample_ts();
        let schema = DocSchema {
            filename_template: Some("{project_name}".into()),
            ..Default::default()
        };
        // An unvalidated slug (e.g. from another platform adapter) in the fallback name.
        let name = schema.render_filename(&sample_vars("a/b c", &ts), &BTreeMap::new(), "pdf");
        assert_eq!(name, "a-b-c-21-12-2026-14-19.pdf");
        assert!(!name.contains('/') && !name.contains(' '), "{name}");
    }
}
