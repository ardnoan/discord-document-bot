use laravel::db::{self, Transaction, col, values};

use crate::config::services::BotSettings;
use crate::domain::schema::PortableDocConfig;
use crate::domain::session_machine::STATUS_GENERATING;
use crate::services::catalog::label_from_filename;
use crate::services::flow::resume_status;
use crate::services::doc_service::DocSessionRow;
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
/// 4. Puts drafts left `generating` by a job that died with the previous process back to
///    collecting, so Create Doc works on them again.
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

    // Fresh install: v1 and v2 commit together, so a failed seed never leaves v1 without v2
    // (the seeder only seeds an empty table and would not retry).
    db::transaction(async |tx| seed_fresh_install(tx).await).await?;

    fill_missing_template_labels().await
}

/// Put drafts left in `generating` by a killed process back to collecting. Only `bot:seed` calls
/// this: the deploy runs it before the server starts, when no generation can be in flight.
/// `ensure_seeded` must not, because every console command (e.g. `bot:register` run from a
/// laptop against the production DB) boots the app while the live server may be generating.
pub async fn reset_stuck_generating_sessions() -> laravel::Result<()> {
    let stuck: Vec<DocSessionRow> = db::table("doc_sessions")
        .filter(col("status").eq(STATUS_GENERATING))
        .get()
        .await?;
    for session in &stuck {
        let status = resume_status(session).await?;
        db::table("doc_sessions")
            .filter(col("id").eq(session.id) & col("status").eq(STATUS_GENERATING))
            .update(values! { status: status, updated_at: laravel::now() })
            .await?;
    }
    if !stuck.is_empty() {
        tracing::info!(count = stuck.len(), "Reset drafts stuck in generating");
    }
    Ok(())
}

/// Seed D2P v1 (both starter templates) and D2P v2 when `doc_types` is empty. Queries through
/// [`db::table`] join `tx` while the transaction callback runs.
async fn seed_fresh_install(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let doc_count = db::table("doc_types").count().await?;
    if doc_count > 0 {
        return Ok(());
    }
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
                description: description,
                output_format: cfg.output_format.as_str(),
                input_mode: cfg.input_mode.as_str(),
                schema_json: schema_json,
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
            updated_at: now,
        })
        .await?;

    // v1 now exists, so this creates v2 exactly as the migration does on an existing install.
    create_d2p_v2_if_missing(tx).await?;

    tracing::info!(
        doc_type_id,
        "Seeded default D2P v1 + v2 document types and starter templates"
    );
    Ok(())
}

/// Create D2P v2 (slug `d2p-v2`, family `d2p`, version 2, active, `pdf`/`free`, schema from the
/// bundled `d2p_schema.yaml`, one Typst template "Nama + tanggal") and return whether it did.
///
/// Called once by migration `2026_12_21_000001` (inside its transaction) and by the fresh-install
/// seed. Skipped on an empty `doc_types` table (a fresh install, where the seeder creates v1
/// first) and when slug `d2p-v2` or (family `d2p`, version 2) already exists. Created even when
/// v1 was deleted.
///
/// **Frozen migration data:** this function, `resources/templates/d2p_v2.typ` and
/// `resources/templates/d2p_schema.yaml` (with [`D2P_V2_TYPST_LABEL`]) are what migration
/// `2026_12_21_000001` writes. Treat them as frozen: a change alters what installs that have not
/// run that migration yet receive, while installs that already ran it keep the old data. Ship a
/// new migration for a deliberate change instead.
pub async fn create_d2p_v2_if_missing(tx: &mut Transaction<'_>) -> laravel::Result<bool> {
    let total = laravel::db::query!(tx, "SELECT COUNT(*) FROM doc_types")
        .scalar::<i64>()
        .await?
        .unwrap_or(0);
    if total == 0 {
        return Ok(false);
    }
    let taken = laravel::db::query!(
        tx,
        "SELECT COUNT(*) FROM doc_types WHERE slug = 'd2p-v2' OR (family = 'd2p' AND version = 2)"
    )
    .scalar::<i64>()
    .await?
    .unwrap_or(0);
    if taken > 0 {
        return Ok(false);
    }

    let cfg = PortableDocConfig::from_json_or_yaml(STARTER_D2P_SCHEMA_YAML)
        .map_err(|e| laravel::Error::msg(format!("D2P schema YAML invalid: {e}")))?;
    let schema_json = cfg
        .schema
        .to_json_pretty()
        .map_err(|e| laravel::Error::msg(format!("D2P schema JSON error: {e}")))?;
    let description = cfg.description.unwrap_or_default();
    let active = true;
    let created_at = laravel::now();
    let updated_at = created_at.clone();

    let doc_type_id = laravel::db::query!(
        tx,
        "INSERT INTO doc_types (slug, name, description, output_format, input_mode, schema_json, \
         is_active, family, version, created_at, updated_at) \
         VALUES ('d2p-v2', 'D2P (Document to Production)', {description}, 'pdf', 'free', \
         {schema_json}, {active}, 'd2p', 2, {created_at}, {updated_at}) RETURNING id"
    )
    .insert_returning_id()
    .await?
    .ok_or_else(|| laravel::Error::msg("Insert D2P v2 tidak mengembalikan id"))?;

    let content = STARTER_D2P_V2_TYPST.as_bytes().to_vec();
    let label = D2P_V2_TYPST_LABEL;
    laravel::db::query!(
        tx,
        "INSERT INTO doc_templates (doc_type_id, version, filename, format, content_bytes, \
         is_active, label, created_at, updated_at) \
         VALUES ({doc_type_id}, 1, 'd2p_v2.typ', 'typst', {content}, {active}, {label}, \
         {created_at}, {updated_at})"
    )
    .insert()
    .await?;

    tracing::info!(doc_type_id, "Created D2P v2 with its starter template");
    Ok(true)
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
