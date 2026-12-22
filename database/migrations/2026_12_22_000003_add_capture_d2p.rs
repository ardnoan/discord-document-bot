use laravel::db::Transaction;

/// D2P v3 "Capture D2P" (start, optional name, photos, done), and `Capture D2P <date>` as the
/// file name of the D2P versions that still use the default pattern.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    crate::services::seeder::rename_default_d2p_files(tx).await?;
    crate::services::seeder::create_capture_d2p_if_missing(tx).await?;
    Ok(())
}
