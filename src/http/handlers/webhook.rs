use laravel::config::Section;
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::config::services::BotSettings;
use crate::services::bot_handler;
use crate::services::discord::{DiscordClient, DiscordInteraction};

pub async fn health() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "service": "discord-doc-bot",
    }))
}

pub async fn discord_interactions(
    settings: Section<BotSettings>,
    request: Request,
) -> laravel::Result<Json<Value>> {
    let raw = request.content().or_abort(400)?;
    let interaction: DiscordInteraction = serde_json::from_slice(raw.as_ref())
        .map_err(|e| laravel::Error::msg(format!("Invalid Discord interaction JSON: {e}")))?;

    let outcome = bot_handler::handle_interaction(&settings, interaction).await?;

    if let Some(job) = outcome.deferred {
        let dc = DiscordClient::new(settings.token.clone(), settings.application_id.clone());
        laravel::task::spawn(async move {
            bot_handler::run_deferred_job(&dc, job).await;
        });
    }

    Ok(Json(outcome.response))
}
