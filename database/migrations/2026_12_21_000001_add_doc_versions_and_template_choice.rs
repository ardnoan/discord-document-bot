use laravel::db::Transaction;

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

    // Existing install: create D2P v2 once (same skip rules as before; see the function docs).
    crate::services::seeder::create_d2p_v2_if_missing(tx).await?;
    Ok(())
}
