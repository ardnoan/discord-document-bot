use laravel::db::Transaction;

/// "Capture D2P" shows photos as wide as the page, unless an admin changed its template.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    crate::services::seeder::widen_capture_d2p_photos(tx).await?;
    Ok(())
}
