use laravel::db::{self, col, values};

use crate::config::services::BotSettings;
use crate::domain::schema::PortableDocConfig;
use crate::services::bot_handler::label_from_filename;
use crate::services::docx_gen::build_starter_docx;

pub const STARTER_D2P_SCHEMA_YAML: &str = include_str!("../../resources/templates/d2p_schema.yaml");
pub const STARTER_D2P_TYPST: &str = include_str!("../../resources/templates/d2p_starter.typ");
pub const STARTER_D2P_V2_TYPST: &str = include_str!("../../resources/templates/d2p_v2.typ");

/// Label of the latest active Typst template of slug `d2p` (D2P v1).
pub const D2P_V1_TYPST_LABEL: &str = "Foto saja (3 per halaman)";
/// Label of the D2P v2 starter template.
pub const D2P_V2_TYPST_LABEL: &str = "Nama + tanggal";

/// Idempotent startup seeding:
/// 1. Ensures `BOOTSTRAP_ADMIN_DISCORD_ID` (if non-empty) exists in `discord_users` with role `admin`.
/// 2. If `doc_types` is empty, seeds D2P v1 (`d2p`, both starter templates `.typ` PDF and
///    `.docx` Word) and D2P v2 (`d2p-v2`, Typst template "Nama + tanggal").
/// 3. Fills template labels that are still NULL; labels already set are never changed.
pub async fn ensure_seeded() -> laravel::Result<()> {
    let settings = laravel::config().section::<BotSettings>().clone();
    let admin_id = settings.bootstrap_admin_discord_id.trim();

    if !admin_id.is_empty() {
        let exists = db::table("discord_users")
            .filter(col("discord_user_id").eq(admin_id))
            .exists()
            .await?;
        let now = laravel::now();
        if !exists {
            db::table("discord_users")
                .insert(values! {
                    discord_user_id: admin_id,
                    username: Option::<String>::None,
                    full_name: "Bootstrap Admin",
                    role: "admin",
                    is_allowed: true,
                    created_at: now.clone(),
                    updated_at: now.clone(),
                })
                .await?;
            tracing::info!(discord_id = admin_id, "Seeded bootstrap admin user");
        } else {
            db::table("discord_users")
                .filter(col("discord_user_id").eq(admin_id))
                .update(values! {
                    role: "admin",
                    is_allowed: true,
                    updated_at: now.clone(),
                })
                .await?;
        }
    }

    let doc_count = db::table("doc_types").count().await?;
    if doc_count == 0 {
        let cfg = PortableDocConfig::from_json_or_yaml(STARTER_D2P_SCHEMA_YAML)
            .map_err(|e| laravel::Error::msg(format!("Starter D2P YAML invalid: {e}")))?;
        let schema_json = cfg
            .schema
            .to_json_pretty()
            .map_err(|e| laravel::Error::msg(format!("Starter D2P JSON error: {e}")))?;
        let description = cfg.description.unwrap_or_default();
        let now = laravel::now();

        let doc_type_id: i64 = db::table("doc_types")
            .insert_get_id(
                values! {
                    slug: cfg.slug,
                    name: cfg.name,
                    description: description.clone(),
                    output_format: cfg.output_format.as_str(),
                    input_mode: cfg.input_mode.as_str(),
                    schema_json: schema_json.clone(),
                    is_active: true,
                    family: "d2p",
                    version: 1,
                    created_at: now.clone(),
                    updated_at: now.clone(),
                },
                "id",
            )
            .await?;

        db::table("doc_templates")
            .insert(values! {
                doc_type_id: doc_type_id,
                version: 1,
                filename: "d2p_starter.typ",
                format: "typst",
                content_bytes: STARTER_D2P_TYPST.as_bytes().to_vec(),
                is_active: true,
                label: D2P_V1_TYPST_LABEL,
                created_at: now.clone(),
                updated_at: now.clone(),
            })
            .await?;

        let starter_docx = build_starter_docx()
            .map_err(|e| laravel::Error::msg(format!("Gagal membuat starter DOCX: {e}")))?;
        db::table("doc_templates")
            .insert(values! {
                doc_type_id: doc_type_id,
                version: 1,
                filename: "d2p_starter.docx",
                format: "docx",
                content_bytes: starter_docx,
                is_active: true,
                label: label_from_filename("d2p_starter.docx"),
                created_at: now.clone(),
                updated_at: now.clone(),
            })
            .await?;

        let v2_id: i64 = db::table("doc_types")
            .insert_get_id(
                values! {
                    slug: "d2p-v2",
                    name: "D2P (Document to Production)",
                    description: description,
                    output_format: "pdf",
                    input_mode: "free",
                    schema_json: schema_json,
                    is_active: true,
                    family: "d2p",
                    version: 2,
                    created_at: now.clone(),
                    updated_at: now.clone(),
                },
                "id",
            )
            .await?;
        db::table("doc_templates")
            .insert(values! {
                doc_type_id: v2_id,
                version: 1,
                filename: "d2p_v2.typ",
                format: "typst",
                content_bytes: STARTER_D2P_V2_TYPST.as_bytes().to_vec(),
                is_active: true,
                label: D2P_V2_TYPST_LABEL,
                created_at: now.clone(),
                updated_at: now,
            })
            .await?;

        tracing::info!(
            doc_type_id,
            v2_id,
            "Seeded default D2P v1 + v2 document types and starter templates"
        );
    }

    fill_missing_template_labels().await
}

/// Give every template whose `label` is NULL a label: the latest active Typst template of
/// slug `d2p` gets [`D2P_V1_TYPST_LABEL`], every other one its filename without extension.
async fn fill_missing_template_labels() -> laravel::Result<()> {
    let d2p_id: Option<i64> = db::table("doc_types")
        .filter(col("slug").eq("d2p"))
        .value("id")
        .await?;
    if let Some(d2p_id) = d2p_id {
        let latest: Option<i64> = db::table("doc_templates")
            .filter(
                col("doc_type_id").eq(d2p_id)
                    & col("format").eq("typst")
                    & col("is_active").eq(true),
            )
            .order_by(col("version").desc())
            .order_by(col("id").desc())
            .value("id")
            .await?;
        if let Some(template_id) = latest {
            db::table("doc_templates")
                .filter(col("id").eq(template_id) & col("label").is_null())
                .update(values! { label: D2P_V1_TYPST_LABEL })
                .await?;
        }
    }

    #[derive(db::FromRow)]
    struct UnlabeledRow {
        id: i64,
        filename: String,
    }
    let unlabeled: Vec<UnlabeledRow> = db::table("doc_templates")
        .select(["id", "filename"])
        .filter(col("label").is_null())
        .get()
        .await?;
    for row in unlabeled {
        db::table("doc_templates")
            .filter(col("id").eq(row.id) & col("label").is_null())
            .update(values! { label: label_from_filename(&row.filename) })
            .await?;
    }
    Ok(())
}
