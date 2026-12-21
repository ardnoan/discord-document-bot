use laravel::db::{self, col, values};

use crate::config::services::BotSettings;
use crate::domain::schema::PortableDocConfig;
use crate::services::docx_gen::build_starter_docx;

pub const STARTER_D2P_SCHEMA_YAML: &str = include_str!("../../resources/templates/d2p_schema.yaml");
pub const STARTER_D2P_TYPST: &str = include_str!("../../resources/templates/d2p_starter.typ");

/// Idempotent startup seeding:
/// 1. Ensures `BOOTSTRAP_ADMIN_DISCORD_ID` (if non-empty) exists in `discord_users` with role `admin`.
/// 2. If `doc_types` is empty, seeds the default `d2p` document type plus both starter
///    templates (`.typ` PDF and `.docx` Word) into the database.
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
        let now = laravel::now();

        let doc_type_id: i64 = db::table("doc_types")
            .insert_get_id(
                values! {
                    slug: cfg.slug,
                    name: cfg.name,
                    description: cfg.description.unwrap_or_default(),
                    output_format: cfg.output_format.as_str(),
                    input_mode: cfg.input_mode.as_str(),
                    schema_json: schema_json,
                    is_active: true,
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
                created_at: now.clone(),
                updated_at: now,
            })
            .await?;

        tracing::info!(
            doc_type_id,
            "Seeded default D2P document type and starter templates"
        );
    }

    Ok(())
}
