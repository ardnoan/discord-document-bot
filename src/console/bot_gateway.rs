use laravel::config::Section;
use laravel::console::{Console, command};

use crate::config::services::BotSettings;
use crate::services::{discord_gateway, seeder};

/// Run Discord bot via WebSocket Gateway (drag-and-drop photos in DM/channels, zero ngrok).
#[command("bot:gateway")]
pub async fn gateway(
    settings: Section<BotSettings>,
    console: &mut Console,
) -> laravel::Result<()> {
    if settings.token.trim().is_empty() {
        return Err(laravel::Error::msg(
            "DISCORD_BOT_TOKEN belum diset di file .env",
        ));
    }
    seeder::ensure_seeded().await?;
    console.success("Menghubungkan ke Discord Gateway... Tekan Ctrl+C untuk berhenti.");
    // Only returns when the Gateway stopped for good, so the command fails.
    Err(discord_gateway::run_gateway_loop((*settings).clone()).await)
}
