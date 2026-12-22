//! Platform-neutral catalog of document choices (active version × active template) and starting a
//! draft session from a choice. No Discord types here, so a Telegram adapter can reuse it: a
//! choice is an `id` (fits Telegram's 64-byte `callback_data` and Discord's 100-char select value)
//! plus a label (fits Discord's 100-char option label).

use laravel::Result;
use laravel::db::{self, col, values};

use crate::domain::schema::{DocSchema, InputMode, OutputFormat};
use crate::domain::session_machine::{
    self, STATUS_CANCELLED, STATUS_COLLECTING_FIELDS, STATUS_COLLECTING_PHOTOS,
};
use crate::services::doc_service::{DocTemplateRow, DocTypeRow};

/// Prefix of every choice id: `pilih:<doc_type_id>:<template_id>`.
pub const CHOICE_PREFIX: &str = "pilih";
/// Most choices offered at once (Discord string select limit).
pub const MAX_CHOICES: usize = 25;
/// Longest choice label in characters (Discord select option limit).
pub const MAX_LABEL_CHARS: usize = 100;

/// One selectable (version, template) pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocChoice {
    pub id: String,
    pub label: String,
}

/// Choice id for a version and one of its templates. At most 47 bytes for any `i64` pair.
pub fn choice_id(doc_type_id: i64, template_id: i64) -> String {
    format!("{CHOICE_PREFIX}:{doc_type_id}:{template_id}")
}

/// Read a choice id back into `(doc_type_id, template_id)`. Only positive decimal ids are
/// accepted; anything else (old button ids, tampered values) is `None`.
pub fn parse_choice_id(id: &str) -> Option<(i64, i64)> {
    let rest = id.strip_prefix(CHOICE_PREFIX)?.strip_prefix(':')?;
    let (doc_type, template) = rest.split_once(':')?;
    Some((parse_positive_id(doc_type)?, parse_positive_id(template)?))
}

fn parse_positive_id(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i64>().ok().filter(|n| *n > 0)
}

/// `<name> v<version> · <template label>`, cut to [`MAX_LABEL_CHARS`] characters (ending in `…`
/// when cut).
pub fn choice_label(name: &str, version: i32, template_label: &str) -> String {
    let full = format!("{name} v{version} · {template_label}");
    if full.chars().count() <= MAX_LABEL_CHARS {
        return full;
    }
    let mut cut: String = full.chars().take(MAX_LABEL_CHARS - 1).collect();
    cut.push('…');
    cut
}

/// Template label derived from a filename: the name without its last extension.
pub fn label_from_filename(filename: &str) -> String {
    let name = filename.trim();
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => name.to_string(),
    }
}

/// Keep the first [`MAX_CHOICES`] choices and log a warning when some are dropped.
pub fn cap_choices(mut choices: Vec<DocChoice>) -> Vec<DocChoice> {
    if choices.len() > MAX_CHOICES {
        tracing::warn!(
            total = choices.len(),
            shown = MAX_CHOICES,
            "Lebih dari {MAX_CHOICES} pilihan dokumen aktif; hanya {MAX_CHOICES} pertama yang ditampilkan"
        );
        choices.truncate(MAX_CHOICES);
    }
    choices
}

#[derive(db::FromRow)]
struct ChoiceTemplateRow {
    id: i64,
    doc_type_id: i64,
    filename: String,
    format: String,
    label: Option<String>,
}

/// Every active version × active template whose format matches the version's output format,
/// ordered by family, version number, then template label. Versions without such a template are
/// left out. At most [`MAX_CHOICES`].
pub async fn list_choices() -> Result<Vec<DocChoice>> {
    let doc_types = async {
        db::table("doc_types")
            .filter(col("is_active").eq(true))
            .get::<DocTypeRow>()
            .await
    };
    let templates = async {
        db::table("doc_templates")
            .select(["id", "doc_type_id", "filename", "format", "label"])
            .filter(col("is_active").eq(true))
            .get::<ChoiceTemplateRow>()
            .await
    };
    let (doc_types, templates) = tokio::try_join!(doc_types, templates)?;

    let mut rows: Vec<(String, i32, String, i64, DocChoice)> = Vec::new();
    for dt in &doc_types {
        let tpl_format = OutputFormat::from_str_loose(&dt.output_format).template_format();
        let family = dt.family.clone().unwrap_or_else(|| dt.slug.clone());
        for tpl in templates
            .iter()
            .filter(|t| t.doc_type_id == dt.id && t.format == tpl_format)
        {
            let label = tpl
                .label
                .clone()
                .unwrap_or_else(|| label_from_filename(&tpl.filename));
            let choice = DocChoice {
                id: choice_id(dt.id, tpl.id),
                label: choice_label(&dt.name, dt.version, &label),
            };
            rows.push((family.clone(), dt.version, label, tpl.id, choice));
        }
    }
    rows.sort_by(|a, b| (&a.0, a.1, &a.2, a.3).cmp(&(&b.0, b.1, &b.2, b.3)));
    Ok(cap_choices(rows.into_iter().map(|r| r.4).collect()))
}

/// Result of [`start_session`].
#[derive(Debug)]
pub enum StartOutcome {
    /// A new draft session exists; show the first step from these values.
    Started {
        session_id: i64,
        doc_type: DocTypeRow,
        /// Label of the pinned template.
        template_label: Option<String>,
        schema: DocSchema,
        status: &'static str,
        step_key: Option<String>,
    },
    /// The version is missing or inactive, or the template is missing, inactive, of another
    /// version, or of a format the version doesn't output. Nothing was changed.
    Unavailable,
}

/// Start a draft for `user_key` (today the Discord user ID, stored in `discord_user_id`):
/// cancel the user's open drafts, then store `doc_type_id` and the pinned `template_id`.
/// `template_id = None` (the old `start_doc:<slug>` button) pins nothing, so generation uses the
/// newest active template.
pub async fn start_session(
    user_key: &str,
    doc_type_id: i64,
    template_id: Option<i64>,
) -> Result<StartOutcome> {
    let doc_type = async {
        db::table("doc_types")
            .filter(col("id").eq(doc_type_id) & col("is_active").eq(true))
            .first::<DocTypeRow>()
            .await
    };
    let template = async {
        let Some(template_id) = template_id else {
            return Ok(None);
        };
        db::table("doc_templates")
            .select(["id", "doc_type_id", "filename", "format", "label"])
            .filter(col("id").eq(template_id) & col("is_active").eq(true))
            .first::<ChoiceTemplateRow>()
            .await
    };
    let (doc_type, template) = tokio::try_join!(doc_type, template)?;
    let Some(doc_type) = doc_type else {
        return Ok(StartOutcome::Unavailable);
    };
    let tpl_format = OutputFormat::from_str_loose(&doc_type.output_format).template_format();
    let template = template.filter(|t| t.doc_type_id == doc_type.id && t.format == tpl_format);
    if template_id.is_some() && template.is_none() {
        return Ok(StartOutcome::Unavailable);
    }

    let schema = DocSchema::from_json(&doc_type.schema_json)
        .map_err(|e| laravel::Error::msg(e.to_string()))?;
    let input_mode = InputMode::from_str_loose(&doc_type.input_mode);
    let (status, step_key) = session_machine::initial_step(input_mode, &schema);

    let now = laravel::now();
    let open = [STATUS_COLLECTING_FIELDS, STATUS_COLLECTING_PHOTOS];
    db::table("doc_sessions")
        .filter(col("discord_user_id").eq(user_key) & col("status").is_in(open))
        .update(values! {
            status: STATUS_CANCELLED,
            updated_at: now.clone(),
        })
        .await?;
    let session_id = db::table("doc_sessions")
        .insert_get_id(
            values! {
                discord_user_id: user_key,
                doc_type_id: doc_type.id,
                status: status,
                current_step_key: step_key.clone(),
                fields_data: "{}",
                template_id: template_id,
                created_at: now.clone(),
                updated_at: now,
            },
            "id",
        )
        .await?;

    Ok(StartOutcome::Started {
        session_id,
        doc_type,
        template_label: template
            .map(|t| t.label.unwrap_or_else(|| label_from_filename(&t.filename))),
        schema,
        status,
        step_key,
    })
}

/// Template to render a session with: the pinned `template_id` while it still exists (even when
/// deactivated since), as long as it belongs to `doc_type_id` and has format `tpl_format`;
/// otherwise (no pin, or the template was deleted) the newest active template of that format.
pub async fn template_for_session(
    doc_type_id: i64,
    tpl_format: &str,
    template_id: Option<i64>,
) -> Result<Option<DocTemplateRow>> {
    if let Some(template_id) = template_id {
        let pinned: Option<DocTemplateRow> = db::table("doc_templates")
            .filter(
                col("id").eq(template_id)
                    & col("doc_type_id").eq(doc_type_id)
                    & col("format").eq(tpl_format),
            )
            .first()
            .await?;
        if pinned.is_some() {
            return Ok(pinned);
        }
    }
    db::table("doc_templates")
        .filter(
            col("doc_type_id").eq(doc_type_id)
                & col("format").eq(tpl_format)
                & col("is_active").eq(true),
        )
        .order_by(col("version").desc())
        .order_by(col("id").desc())
        .first()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choice_ids_round_trip_and_fit_telegram() {
        assert_eq!(choice_id(12, 5), "pilih:12:5");
        assert_eq!(parse_choice_id(&choice_id(12, 5)), Some((12, 5)));
        assert!(choice_id(i64::MAX, i64::MAX).len() <= 64);
        assert_eq!(
            parse_choice_id(&choice_id(i64::MAX, i64::MAX)),
            Some((i64::MAX, i64::MAX))
        );
        for bad in [
            "pilih:x:1",
            "pilih:1",
            "pilih:1:",
            "pilih::1",
            "pilih:1:2:3",
            "pilih:+1:2",
            "pilih:-1:2",
            "pilih:0:2",
            "start_doc:d2p",
            "",
        ] {
            assert_eq!(parse_choice_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn choice_label_truncates_to_100_chars() {
        assert_eq!(
            choice_label("D2P (Document to Production)", 2, "Nama + tanggal"),
            "D2P (Document to Production) v2 · Nama + tanggal"
        );
        let long = choice_label(&"é".repeat(80), 12, &"ü".repeat(80));
        assert_eq!(long.chars().count(), 100);
        assert!(long.starts_with("éé"));
        assert!(long.ends_with('…'));
        let exact = "a".repeat(100 - " v1 · b".chars().count());
        assert_eq!(choice_label(&exact, 1, "b").chars().count(), 100);
        assert!(!choice_label(&exact, 1, "b").ends_with('…'));
    }

    fn choice(n: usize) -> DocChoice {
        DocChoice {
            id: choice_id(n as i64, n as i64),
            label: format!("Pilihan {n}"),
        }
    }

    #[test]
    fn choices_are_capped_at_25() {
        let capped = cap_choices((1..=26).map(choice).collect());
        assert_eq!(capped.len(), MAX_CHOICES);
        assert_eq!(capped.last().unwrap().id, "pilih:25:25");
        assert_eq!(cap_choices((1..=3).map(choice).collect()).len(), 3);
    }
}
