use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

use crate::config::services::BotSettings;
use crate::services::bot_handler;
use crate::services::discord::{DiscordClient, DiscordInteraction, DiscordMessage};

// Gateway intents: GUILDS (1) | GUILD_MESSAGES (512) | DIRECT_MESSAGES (4096) | MESSAGE_CONTENT (32768)
const GATEWAY_INTENTS: u64 = 1 | (1 << 9) | (1 << 12) | (1 << 15);

/// Runs a persistent Discord Gateway WebSocket loop with heartbeat and automatic reconnect.
/// Great for local development (no ngrok) or always-on VPS, allowing direct drag-and-drop
/// photo uploads in DM/channels plus instant handling of slash commands & buttons.
pub async fn run_gateway_loop(settings: BotSettings) {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let dc = DiscordClient::new(settings.token.clone(), settings.application_id.clone());

    loop {
        match run_single_session(&dc, &settings).await {
            Ok(()) => {
                tracing::info!("Discord gateway session closed, reconnecting in 5s...");
            }
            Err(err) => {
                tracing::warn!(error = %err, "Discord gateway error, reconnecting in 5s...");
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn run_single_session(dc: &DiscordClient, settings: &BotSettings) -> laravel::Result<()> {
    let gw_url = dc.get_gateway_url().await?;
    tracing::info!(url = %gw_url, "Connecting to Discord Gateway...");

    let (ws_stream, _) = connect_async(&gw_url)
        .await
        .map_err(|e| laravel::Error::msg(format!("WebSocket connect failed: {e}")))?;
    let (write, mut read) = ws_stream.split();
    let writer = Arc::new(Mutex::new(write));
    let seq = Arc::new(AtomicI64::new(-1));
    let mut heartbeat_task: Option<tokio::task::JoinHandle<()>> = None;

    while let Some(frame) = read.next().await {
        let frame = match frame {
            Ok(f) => f,
            Err(e) => {
                if let Some(h) = heartbeat_task.take() {
                    h.abort();
                }
                return Err(laravel::Error::msg(format!("Gateway read error: {e}")));
            }
        };

        let text = match frame {
            Message::Text(t) => t.to_string(),
            Message::Close(c) => {
                if let Some(h) = heartbeat_task.take() {
                    h.abort();
                }
                tracing::info!(close = ?c, "Discord Gateway closed connection");
                return Ok(());
            }
            _ => continue,
        };

        let payload: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => continue,
        };

        if let Some(s) = payload["s"].as_i64() {
            seq.store(s, Ordering::Relaxed);
        }

        let op = payload["op"].as_u64().unwrap_or(99);
        match op {
            10 => {
                // HELLO: start heartbeat + send IDENTIFY
                let interval_ms = payload["d"]["heartbeat_interval"].as_u64().unwrap_or(41_250);
                if let Some(h) = heartbeat_task.take() {
                    h.abort();
                }
                let hb_writer = Arc::clone(&writer);
                let hb_seq = Arc::clone(&seq);
                heartbeat_task = Some(tokio::spawn(async move {
                    let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
                    // Skip immediate first tick
                    ticker.tick().await;
                    loop {
                        ticker.tick().await;
                        let s = hb_seq.load(Ordering::Relaxed);
                        let d = if s >= 0 { json!(s) } else { Value::Null };
                        let hb = json!({ "op": 1, "d": d }).to_string();
                        if hb_writer.lock().await.send(Message::Text(hb.into())).await.is_err() {
                            break;
                        }
                    }
                }));

                let identify = json!({
                    "op": 2,
                    "d": {
                        "token": settings.token.trim(),
                        "intents": GATEWAY_INTENTS,
                        "properties": {
                            "os": std::env::consts::OS,
                            "browser": "discord-doc-bot",
                            "device": "discord-doc-bot",
                        }
                    }
                })
                .to_string();
                writer
                    .lock()
                    .await
                    .send(Message::Text(identify.into()))
                    .await
                    .map_err(|e| laravel::Error::msg(format!("IDENTIFY send failed: {e}")))?;
            }
            1 => {
                // Heartbeat requested immediately
                let s = seq.load(Ordering::Relaxed);
                let d = if s >= 0 { json!(s) } else { Value::Null };
                let hb = json!({ "op": 1, "d": d }).to_string();
                let _ = writer.lock().await.send(Message::Text(hb.into())).await;
            }
            7 | 9 => {
                // Reconnect / Invalid Session
                if let Some(h) = heartbeat_task.take() {
                    h.abort();
                }
                return Ok(());
            }
            0 => {
                // DISPATCH
                let event = payload["t"].as_str().unwrap_or("");
                match event {
                    "READY" => {
                        let user = payload["d"]["user"]["username"].as_str().unwrap_or("bot");
                        tracing::info!(bot = user, "Discord Gateway READY!");
                    }
                    "MESSAGE_CREATE" => {
                        if let Ok(msg) = serde_json::from_value::<DiscordMessage>(payload["d"].clone())
                        {
                            let dc_clone = dc.clone();
                            let settings_clone = settings.clone();
                            laravel::task::spawn(async move {
                                if let Err(err) = bot_handler::handle_gateway_message(
                                    &dc_clone,
                                    &settings_clone,
                                    msg,
                                )
                                .await
                                {
                                    tracing::error!(error = %err, "Failed handling MESSAGE_CREATE");
                                }
                            });
                        }
                    }
                    "INTERACTION_CREATE" => {
                        if let Ok(inter) =
                            serde_json::from_value::<DiscordInteraction>(payload["d"].clone())
                        {
                            let dc_clone = dc.clone();
                            let settings_clone = settings.clone();
                            laravel::task::spawn(async move {
                                let iid = inter.id.clone();
                                let itoken = inter.token.clone();
                                match bot_handler::handle_interaction(&settings_clone, inter).await {
                                    Ok(outcome) => {
                                        let callback = dc_clone
                                            .create_interaction_callback(
                                                &iid,
                                                &itoken,
                                                outcome.response,
                                            )
                                            .await;
                                        match (callback, outcome.deferred) {
                                            (Ok(()), Some(job)) => {
                                                bot_handler::run_deferred_job(&dc_clone, job).await;
                                            }
                                            (Ok(()), None) => {}
                                            // Discord never got the reply, so `@original` does not
                                            // exist and nobody would see the job's result.
                                            (Err(err), job) => {
                                                tracing::warn!(
                                                    error = %err,
                                                    skipped_job = job.is_some(),
                                                    "Gateway interaction callback failed; deferred job not run"
                                                );
                                                if let Some(job) = job {
                                                    bot_handler::abandon_deferred_job(job).await;
                                                }
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        tracing::error!(error = %err, "Gateway INTERACTION_CREATE failed");
                                    }
                                }
                            });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    if let Some(h) = heartbeat_task.take() {
        h.abort();
    }
    Ok(())
}
