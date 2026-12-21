use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;

use crate::config::services::BotSettings;
use crate::routes;
use crate::services::{discord_gateway, seeder};

laravel::db::migrations!(fn migrations = "database/migrations");

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(migrations())
        .with_middleware(|middleware, _| {
            // Trust reverse proxies on Render / Koyeb so HTTPS & client IP are detected accurately
            middleware.trust_proxies(["*"]);
        })
        .with_routing(|routing, _| {
            routing
                .web(routes::web::routes)
                .routes(routes::webhooks::routes);
        })
        .booted(async |_| {
            if let Err(err) = seeder::ensure_seeded().await {
                tracing::debug!(error = %err, "Startup seed skipped (run `migrate` first if DB is empty)");
            }

            // Optionally run the Discord Gateway WebSocket inside the server process
            let settings = laravel::config().section::<BotSettings>().clone();
            if settings.enable_gateway && !settings.token.trim().is_empty() {
                tracing::info!("DISCORD_ENABLE_GATEWAY=true — starting background Gateway listener");
                laravel::task::spawn(async move {
                    discord_gateway::run_gateway_loop(settings).await;
                });
            }

            Ok(())
        })
}
