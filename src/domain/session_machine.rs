use std::collections::BTreeMap;

use crate::domain::lang::{pick, tr};
use crate::domain::schema::{DocSchema, FieldDef, InputMode};

pub const STATUS_COLLECTING_FIELDS: &str = "collecting_fields";
pub const STATUS_COLLECTING_PHOTOS: &str = "collecting_photos";
pub const STATUS_GENERATING: &str = "generating";
pub const STATUS_COMPLETED: &str = "completed";
pub const STATUS_CANCELLED: &str = "cancelled";

/// Compute the initial `(status, current_step_key)` for a freshly started session.
pub fn initial_step(input_mode: InputMode, schema: &DocSchema) -> (&'static str, Option<String>) {
    match input_mode {
        InputMode::Free => (STATUS_COLLECTING_PHOTOS, None),
        InputMode::Guided => {
            if let Some(first_field) = schema.fields.first() {
                (STATUS_COLLECTING_FIELDS, Some(first_field.key.clone()))
            } else if let Some(first_section) = schema.photo_sections.first() {
                (STATUS_COLLECTING_PHOTOS, Some(first_section.key.clone()))
            } else {
                (STATUS_COLLECTING_PHOTOS, None)
            }
        }
    }
}

/// Whether the draft can go on without an answer: `field_key` and every field after it are optional.
pub fn rest_is_optional(schema: &DocSchema, field_key: &str) -> bool {
    let mut rest = schema.fields.iter().skip_while(|f| f.key != field_key).peekable();
    rest.peek().is_some() && rest.all(|f| !f.required)
}

/// The collecting status a draft on step `current_step_key` belongs in: fields while that step
/// is one of the schema's fields, photos otherwise (also when the schema can't be read).
pub fn collecting_status_for_step(
    schema: Option<&DocSchema>,
    current_step_key: Option<&str>,
) -> &'static str {
    match (schema, current_step_key) {
        (Some(schema), Some(key)) if schema.find_field(key).is_some() => STATUS_COLLECTING_FIELDS,
        _ => STATUS_COLLECTING_PHOTOS,
    }
}

/// Given the field key that was just answered (or skipped), return the next `(status, current_step_key)`.
pub fn advance_after_field(
    schema: &DocSchema,
    current_field_key: &str,
) -> (&'static str, Option<String>) {
    if let Some(pos) = schema.fields.iter().position(|f| f.key == current_field_key) {
        if let Some(next_field) = schema.fields.get(pos + 1) {
            return (STATUS_COLLECTING_FIELDS, Some(next_field.key.clone()));
        }
    }
    if let Some(first_section) = schema.photo_sections.first() {
        (STATUS_COLLECTING_PHOTOS, Some(first_section.key.clone()))
    } else {
        (STATUS_COLLECTING_PHOTOS, None)
    }
}

/// Return the next photo section key after `current_section_key`, or `None` if all sections are done.
pub fn next_photo_section(
    schema: &DocSchema,
    current_section_key: Option<&str>,
) -> Option<String> {
    let key = current_section_key?;
    let pos = schema.photo_sections.iter().position(|s| s.key == key)?;
    schema.photo_sections.get(pos + 1).map(|s| s.key.clone())
}

/// Return the previous photo section key before `current_section_key`, or `None` if at the first section.
pub fn prev_photo_section(
    schema: &DocSchema,
    current_section_key: Option<&str>,
) -> Option<String> {
    let key = current_section_key?;
    let pos = schema.photo_sections.iter().position(|s| s.key == key)?;
    if pos == 0 {
        None
    } else {
        schema.photo_sections.get(pos - 1).map(|s| s.key.clone())
    }
}

/// Return required fields that have not been filled yet (only enforced in Guided mode).
pub fn missing_required_fields<'a>(
    input_mode: InputMode,
    schema: &'a DocSchema,
    fields_data: &BTreeMap<String, String>,
) -> Vec<&'a FieldDef> {
    if input_mode == InputMode::Free {
        return Vec::new();
    }
    schema
        .fields
        .iter()
        .filter(|f| {
            f.required
                && fields_data
                    .get(&f.key)
                    .map(|v| v.trim().is_empty())
                    .unwrap_or(true)
        })
        .collect()
}

/// Validate photo requirements before generating the document.
pub fn missing_required_photos(
    input_mode: InputMode,
    schema: &DocSchema,
    counts_by_section: &BTreeMap<String, usize>,
    total_photos: usize,
) -> Vec<String> {
    let mut errors = Vec::new();
    if input_mode == InputMode::Free || schema.photo_sections.is_empty() {
        if total_photos == 0 {
            errors.push(pick("No photos uploaded yet. Send at least 1 photo first.", "Belum ada foto yang diunggah. Kirim minimal 1 foto terlebih dahulu.").into());
        }
        return errors;
    }

    for section in &schema.photo_sections {
        let count = counts_by_section.get(&section.key).copied().unwrap_or(0);
        if count < section.min_photos {
            errors.push(tr!("Section \"{}\" needs at least {} photo(s) (now: {}).", "Bagian \"{}\" butuh minimal {} foto (saat ini: {}).",
                section.label, section.min_photos, count
            ));
        }
    }

    if total_photos == 0 && errors.is_empty() {
        errors.push(pick("No photos uploaded yet.", "Belum ada foto yang diunggah.").into());
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::schema::PhotoSectionDef;

    fn sample_schema() -> DocSchema {
        DocSchema {
            fields: vec![
                FieldDef {
                    key: "project".into(),
                    label: "Project".into(),
                    required: true,
                    placeholder: None,
                },
                FieldDef {
                    key: "pic".into(),
                    label: "PIC".into(),
                    required: false,
                    placeholder: None,
                },
            ],
            photo_sections: vec![
                PhotoSectionDef {
                    key: "pre_check".into(),
                    label: "Pre-Check".into(),
                    min_photos: 1,
                    description: None,
                },
                PhotoSectionDef {
                    key: "approval".into(),
                    label: "Approval".into(),
                    min_photos: 1,
                    description: None,
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn guided_transitions_fields_then_sections() {
        let schema = sample_schema();
        let (st, step) = initial_step(InputMode::Guided, &schema);
        assert_eq!(st, STATUS_COLLECTING_FIELDS);
        assert_eq!(step.as_deref(), Some("project"));

        let (st, step) = advance_after_field(&schema, "project");
        assert_eq!(st, STATUS_COLLECTING_FIELDS);
        assert_eq!(step.as_deref(), Some("pic"));

        let (st, step) = advance_after_field(&schema, "pic");
        assert_eq!(st, STATUS_COLLECTING_PHOTOS);
        assert_eq!(step.as_deref(), Some("pre_check"));

        assert_eq!(
            next_photo_section(&schema, Some("pre_check")).as_deref(),
            Some("approval")
        );
        assert_eq!(next_photo_section(&schema, Some("approval")), None);
    }

    #[test]
    fn free_mode_starts_directly_at_photos() {
        let schema = sample_schema();
        let (st, step) = initial_step(InputMode::Free, &schema);
        assert_eq!(st, STATUS_COLLECTING_PHOTOS);
        assert_eq!(step, None);
    }

    #[test]
    fn validates_required_photos_in_guided_mode() {
        let schema = sample_schema();
        let mut counts = BTreeMap::new();
        counts.insert("pre_check".into(), 1);
        let errs = missing_required_photos(InputMode::Guided, &schema, &counts, 1);
        assert_eq!(errs.len(), 1);
        assert!(errs[0].contains("Approval"));
    }
}
