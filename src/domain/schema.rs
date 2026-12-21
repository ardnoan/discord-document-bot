use std::collections::{BTreeMap, HashSet};

use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SchemaError {
    #[error("Schema tidak valid: {0}")]
    Invalid(String),
    #[error("Gagal memparsing JSON schema: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Gagal memparsing YAML schema: {0}")]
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
    pub fn from_json(s: &str) -> Result<Self, SchemaError> {
        let schema: Self = serde_json::from_str(s)?;
        schema.validate()?;
        Ok(schema)
    }

    pub fn from_json_or_yaml(s: &str) -> Result<Self, SchemaError> {
        let trimmed = s.trim();
        let schema: Self = if trimmed.starts_with('{') {
            serde_json::from_str(trimmed)?
        } else {
            yaml_serde::from_str(trimmed)?
        };
        schema.validate()?;
        Ok(schema)
    }

    pub fn to_json_pretty(&self) -> Result<String, SchemaError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn to_yaml(&self) -> Result<String, SchemaError> {
        Ok(yaml_serde::to_string(self)?)
    }

    pub fn validate(&self) -> Result<(), SchemaError> {
        let mut field_keys = HashSet::new();
        for f in &self.fields {
            validate_key(&f.key, "field")?;
            if f.label.trim().is_empty() {
                return Err(SchemaError::Invalid(format!(
                    "Label untuk field '{}' tidak boleh kosong",
                    f.key
                )));
            }
            if !field_keys.insert(f.key.as_str()) {
                return Err(SchemaError::Invalid(format!(
                    "Duplikat key field: '{}'",
                    f.key
                )));
            }
        }

        let mut section_keys = HashSet::new();
        for s in &self.photo_sections {
            validate_key(&s.key, "photo_section")?;
            if s.label.trim().is_empty() {
                return Err(SchemaError::Invalid(format!(
                    "Label untuk section foto '{}' tidak boleh kosong",
                    s.key
                )));
            }
            if !section_keys.insert(s.key.as_str()) {
                return Err(SchemaError::Invalid(format!(
                    "Duplikat key section foto: '{}'",
                    s.key
                )));
            }
        }

        if self.image_rules.max_width_px < 200 || self.image_rules.max_width_px > 4096 {
            return Err(SchemaError::Invalid(
                "max_width_px harus antara 200 dan 4096".into(),
            ));
        }
        if self.image_rules.jpeg_quality < 30 || self.image_rules.jpeg_quality > 100 {
            return Err(SchemaError::Invalid(
                "jpeg_quality harus antara 30 dan 100".into(),
            ));
        }
        if self.image_rules.max_photos_per_doc == 0 || self.image_rules.max_photos_per_doc > 100 {
            return Err(SchemaError::Invalid(
                "max_photos_per_doc harus antara 1 dan 100".into(),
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

    /// Build a safe output filename from `filename_template` (or default `{slug}-{date}`).
    pub fn render_filename(
        &self,
        slug: &str,
        fields: &BTreeMap<String, String>,
        ext: &str,
    ) -> String {
        let tpl = self
            .filename_template
            .as_deref()
            .unwrap_or("{slug}-{date}");
        let date_str = Utc::now().format("%Y%m%d-%H%M").to_string();
        let mut out = tpl.replace("{slug}", slug).replace("{date}", &date_str);
        for (k, v) in fields {
            out = out.replace(&format!("{{{k}}}"), v);
        }
        let re_unused = Regex::new(r"\{[a-zA-Z0-9_-]+\}").expect("valid regex");
        out = re_unused.replace_all(&out, "").to_string();

        let sanitized: String = out
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let re_dash = Regex::new(r"-+").expect("valid regex");
        let base = re_dash
            .replace_all(&sanitized, "-")
            .trim_matches('-')
            .to_string();
        let final_base = if base.is_empty() {
            format!("{slug}-{date_str}")
        } else {
            base
        };
        let max_len = final_base.len().min(80);
        format!("{}.{}", &final_base[..max_len], ext)
    }
}

impl PortableDocConfig {
    pub fn from_json_or_yaml(s: &str) -> Result<Self, SchemaError> {
        let trimmed = s.trim();
        let cfg: Self = if trimmed.starts_with('{') {
            serde_json::from_str(trimmed)?
        } else {
            yaml_serde::from_str(trimmed)?
        };
        validate_key(&cfg.slug, "slug")?;
        if cfg.name.trim().is_empty() {
            return Err(SchemaError::Invalid("name tidak boleh kosong".into()));
        }
        cfg.schema.validate()?;
        Ok(cfg)
    }
}

pub fn validate_key(key: &str, kind: &str) -> Result<(), SchemaError> {
    if key.is_empty() || key.len() > 64 {
        return Err(SchemaError::Invalid(format!(
            "Key {kind} '{key}' harus 1-64 karakter"
        )));
    }
    if !key
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err(SchemaError::Invalid(format!(
            "Key {kind} '{key}' hanya boleh huruf kecil, angka, '_', atau '-'"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let name = schema.render_filename("d2p", &fields, "pdf");
        assert_eq!(name, "d2p-Billing-API-v2-1.pdf");
    }
}
