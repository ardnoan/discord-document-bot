use laravel::db::Transaction;

use crate::domain::schema::PortableDocConfig;

/// Snapshot of the D2P v2 starter at the time of this migration (later edits to the file only
/// affect fresh installs through the seeder).
const D2P_V2_TYPST: &str = include_str!("../../resources/templates/d2p_v2.typ");
const D2P_SCHEMA_YAML: &str = include_str!("../../resources/templates/d2p_schema.yaml");

/// Document versions (`family` + `version`), template labels (several active templates per
/// version), the template a session picked, and D2P v2. Additive only: existing rows keep working.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("doc_types", |table| {
            table.string("family").nullable();
            table.integer("version").default(1);
        })
        .await?;
    tx.schema()
        .alter("doc_templates", |table| {
            table.string("label").nullable();
        })
        .await?;
    tx.schema()
        .alter("doc_sessions", |table| {
            table.big_integer("template_id").nullable();
        })
        .await?;

    // Existing rows: every slug becomes its own family at version 1. Slugs are unique, so the
    // (family, version) index below can't collide on old data.
    laravel::db::query!(
        tx,
        "UPDATE doc_types SET family = slug WHERE family IS NULL"
    )
    .update()
    .await?;
    tx.schema()
        .alter("doc_types", |table| {
            table.unique(["family", "version"]);
        })
        .await?;

    create_d2p_v2(tx).await
}

/// Create D2P v2 once. Skipped on an empty database (a fresh install, where the seeder creates
/// v1 and v2) and when slug `d2p-v2` or (family `d2p`, version 2) already exists.
async fn create_d2p_v2(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let total = laravel::db::query!(tx, "SELECT COUNT(*) FROM doc_types")
        .scalar::<i64>()
        .await?
        .unwrap_or(0);
    if total == 0 {
        return Ok(());
    }
    let taken = laravel::db::query!(
        tx,
        "SELECT COUNT(*) FROM doc_types WHERE slug = 'd2p-v2' OR (family = 'd2p' AND version = 2)"
    )
    .scalar::<i64>()
    .await?
    .unwrap_or(0);
    if taken > 0 {
        return Ok(());
    }

    let cfg = PortableDocConfig::from_json_or_yaml(D2P_SCHEMA_YAML)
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

    let content = D2P_V2_TYPST.as_bytes().to_vec();
    laravel::db::query!(
        tx,
        "INSERT INTO doc_templates (doc_type_id, version, filename, format, content_bytes, \
         is_active, label, created_at, updated_at) \
         VALUES ({doc_type_id}, 1, 'd2p_v2.typ', 'typst', {content}, {active}, 'Nama + tanggal', \
         {created_at}, {updated_at})"
    )
    .insert()
    .await?;

    tracing::info!(
        doc_type_id,
        "Migration created D2P v2 with its starter template"
    );
    Ok(())
}
