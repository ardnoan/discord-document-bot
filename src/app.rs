use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;

use crate::config::services::{
    BotSettings, WEAK_ADMIN_PASSWORD_MESSAGE, admin_password_is_weak, invalid_trusted_proxy,
    parse_trusted_proxies,
};
use crate::routes;
use crate::services::{discord_gateway, seeder};

laravel::db::migrations!(fn migrations = "database/migrations");

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(migrations())
        .with_middleware(|middleware, config| {
            // Only trust `X-Forwarded-*` from the proxies in TRUSTED_PROXIES (`*` on Render / Koyeb).
            // Empty = trust none, so clients can't spoof their IP on direct hosting (Wispbyte).
            let proxies = parse_trusted_proxies(&config.section::<BotSettings>().trusted_proxies);
            // On an invalid entry nothing is trusted. This runs before logging starts, so the
            // warning is logged in `booted` instead (see `invalid_trusted_proxy`).
            if !proxies.is_empty() {
                let _ = middleware.try_trust_proxies(&proxies);
            }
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

            // Optionally run the Discord Gateway WebSocket inside the server process.
            // `booted` also runs for console commands (migrate, bot:seed, bot:gateway, ...),
            // so only the `serve` process may start it, otherwise each command opens its own
            // short-lived Gateway session (and `bot:gateway` would run two).
            let settings = laravel::config().section::<BotSettings>().clone();
            if is_serve_process() && admin_password_is_weak(&settings.admin_password) {
                // The bot keeps running; only /admin login is locked (see admin::login_submit).
                tracing::warn!("{WEAK_ADMIN_PASSWORD_MESSAGE}");
            }
            if is_serve_process()
                && let Some(entry) =
                    invalid_trusted_proxy(&parse_trusted_proxies(&settings.trusted_proxies))
            {
                tracing::warn!(
                    "TRUSTED_PROXIES tidak valid (\"{entry}\"), tidak ada proxy yang dipercaya. Pisahkan dengan koma, contoh: 10.0.0.0/8,*"
                );
            }
            if settings.enable_gateway && !settings.token.trim().is_empty() && is_serve_process() {
                tracing::info!("DISCORD_ENABLE_GATEWAY=true — starting background Gateway listener");
                laravel::task::spawn(async move {
                    discord_gateway::run_gateway_loop(settings).await;
                });
            }

            Ok(())
        })
}

/// True when this process runs the HTTP server: `serve`, or no command at all
/// (laravel-rust then defaults to `serve`). Global flags before the command are skipped.
fn is_serve_process() -> bool {
    is_serve_command(std::env::args().skip(1))
}

fn is_serve_command(mut args: impl Iterator<Item = String>) -> bool {
    match args.find(|arg| !arg.starts_with('-')) {
        None => true,
        Some(command) => command == "serve",
    }
}

#[cfg(test)]
mod tests {
    use super::is_serve_command;

    fn check(args: &[&str]) -> bool {
        is_serve_command(args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn only_serve_starts_the_gateway() {
        assert!(check(&[]));
        assert!(check(&["serve"]));
        assert!(check(&["serve", "--port", "9000"]));
        assert!(check(&["-v"]));
        assert!(!check(&["migrate", "--force"]));
        assert!(!check(&["bot:seed"]));
        assert!(!check(&["bot:gateway"]));
        assert!(!check(&["bot:register"]));
    }
}
