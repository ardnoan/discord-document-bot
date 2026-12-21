use laravel::config::Section;
use laravel::console::{Console, command};

use crate::config::services::BotSettings;
use crate::services::discord::DiscordClient;

/// Register Discord slash commands globally or to a specific guild (`--guild-id`).
#[command("bot:register")]
pub async fn register(
    /// Optional Guild ID override (defaults to DISCORD_GUILD_ID in .env; empty = global).
    #[arg(long)]
    guild_id: Option<String>,
    settings: Section<BotSettings>,
    console: &mut Console,
) -> laravel::Result<()> {
    if settings.token.trim().is_empty() {
        return Err(laravel::Error::msg(
            "DISCORD_BOT_TOKEN belum diset di file .env",
        ));
    }
    if settings.application_id.trim().is_empty() {
        return Err(laravel::Error::msg(
            "DISCORD_APPLICATION_ID belum diset di file .env",
        ));
    }

    let target_guild = guild_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            let g = settings.guild_id.trim();
            if g.is_empty() { None } else { Some(g) }
        });

    let dc = DiscordClient::new(settings.token.clone(), settings.application_id.clone());
    let res = dc.register_commands(target_guild).await?;
    let count = res.as_array().map(|a| a.len()).unwrap_or(0);

    match target_guild {
        Some(gid) => console.success(format!(
            "{count} slash command berhasil didaftarkan ke server/guild {gid} (instan!)."
        )),
        None => console.success(format!(
            "{count} slash command global berhasil didaftarkan (propagasi Discord 1-60 menit)."
        )),
    }

    Ok(())
}
