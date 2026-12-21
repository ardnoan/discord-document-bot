use laravel::console::{Console, command};

use crate::services::seeder;

/// Seed bootstrap admin user and default D2P document type + starter templates.
#[command("bot:seed")]
pub async fn seed(console: &mut Console) -> laravel::Result<()> {
    seeder::ensure_seeded().await?;
    seeder::reset_stuck_generating_sessions().await?;
    console.success("Seeding selesai (admin bootstrap & starter D2P siap).");
    Ok(())
}
