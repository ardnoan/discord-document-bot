use laravel::config::Section;
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::config::services::BotSettings;
use crate::domain::lang;
use crate::services::bot_handler;
use crate::services::discord::{DiscordClient, DiscordInteraction};

/// How long a deferred job waits so Discord has the interaction response before the job edits
/// `@original`. The response leaves within milliseconds; this is margin, and the job takes
/// seconds anyway (downloads, rendering).
const WEBHOOK_DEFERRED_DELAY: std::time::Duration = std::time::Duration::from_millis(1500);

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
    lang::scope(lang::default(), answer_interaction(&settings, request)).await
}

async fn answer_interaction(
    settings: &BotSettings,
    request: Request,
) -> laravel::Result<Json<Value>> {
    let raw = request.content().or_abort(400)?;
    let interaction: DiscordInteraction = serde_json::from_slice(raw.as_ref())
        .map_err(|e| laravel::Error::msg(format!("Invalid Discord interaction JSON: {e}")))?;

    let outcome = bot_handler::handle_interaction(settings, interaction).await?;

    if let Some(job) = outcome.deferred {
        let dc = DiscordClient::new(settings.token.clone(), settings.application_id.clone());
        laravel::task::spawn(lang::scope(lang::current(), async move {
            // `@original` only exists once Discord has processed this HTTP response, and the
            // handler can't run code after returning it, so the job waits a moment first.
            tokio::time::sleep(WEBHOOK_DEFERRED_DELAY).await;
            bot_handler::run_deferred_job(&dc, job).await;
        }));
    }

    Ok(Json(outcome.response))
}
