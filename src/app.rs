use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;

use crate::config::services::{
    BotSettings, WEAK_ADMIN_PASSWORD_MESSAGE, admin_password_is_weak, invalid_trusted_proxy,
    parse_trusted_proxies,
};
use crate::domain::lang::{self, Lang};
use crate::http::middleware::language::use_language;
use crate::routes;
use crate::services::discord::DiscordClient;
use crate::services::telegram::TelegramClient;
use crate::services::{discord_gateway, preview, seeder, telegram_bot};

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
            let language = &config.section::<BotSettings>().default_language;
            lang::set_default(Lang::parse(language).unwrap_or_default());
            middleware.web(|web| {
                web.append(use_language);
            });
        })
        .with_views(|views, _| {
            views.minijinja(|environment| {
                // `{{ tr("English", "Indonesia") }}`: the text in the reader's language.
                environment.add_function("tr", |en: String, id: String| {
                    lang::pick(&en, &id).to_string()
                });
                environment.add_function("lang", || lang::current().code());
            });
        })
        .with_routing(|routing, _| {
            routing
                .web(routes::web::routes)
                .routes(routes::webhooks::routes);
        })
        .with_services(|app| {
            // Built on first use. Tests swap in a client that talks to a fake Discord server.
            app.singleton(async |app| {
                let settings = app.config().section::<BotSettings>();
                Ok(DiscordClient::new(
                    settings.token.clone(),
                    settings.application_id.clone(),
                ))
            });
            app.singleton(async |app| {
                let settings = app.config().section::<BotSettings>();
                Ok(TelegramClient::new(&settings.telegram_token))
            });
        })
        .booted(async |_| {
            // The admin preview child renders one document from stdin and exits: no database,
            // no Gateway, no startup warnings (see services::preview).
            if is_preview_child_process() {
                return Ok(());
            }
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
            if !settings.telegram_token.trim().is_empty() && is_serve_process() {
                tracing::info!("TELEGRAM_BOT_TOKEN terisi — starting Telegram bot");
                laravel::task::spawn(telegram_bot::serve_telegram(settings.clone()));
            }
            if settings.enable_gateway
                && !settings.token.trim().is_empty()
                && !settings.application_id.trim().is_empty()
                && is_serve_process()
            {
                // Discord replaces the whole list, so an update can bring new commands by itself.
                let settings = settings.clone();
                laravel::task::spawn(async move {
                    let client = DiscordClient::new(settings.token, settings.application_id);
                    match client.register_commands(Some(&settings.guild_id)).await {
                        Ok(_) => tracing::info!("Discord slash commands are up to date"),
                        Err(err) => tracing::warn!(error = %err, "Registering slash commands failed"),
                    }
                });
            }
            if settings.enable_gateway && !settings.token.trim().is_empty() && is_serve_process() {
                tracing::info!("DISCORD_ENABLE_GATEWAY=true — starting background Gateway listener");
                laravel::task::spawn(discord_gateway::serve_gateway(settings));
            }

            Ok(())
        })
}

/// True when this process runs the HTTP server: `serve`, or no command at all
/// (laravel-rust then defaults to `serve`). Global flags before the command are skipped.
fn is_serve_process() -> bool {
    is_serve_command(std::env::args().skip(1))
}

fn is_serve_command(args: impl Iterator<Item = String>) -> bool {
    command_name(args).is_none_or(|command| command == "serve")
}

/// True when this process is an admin preview child (`preview:render`).
fn is_preview_child_process() -> bool {
    command_name(std::env::args().skip(1)).as_deref() == Some(preview::CHILD_COMMAND)
}

/// The command this process runs: the first argument that is not a flag.
fn command_name(mut args: impl Iterator<Item = String>) -> Option<String> {
    args.find(|arg| !arg.starts_with('-'))
}

#[cfg(test)]
mod tests {
    use super::{command_name, is_serve_command};

    fn check(args: &[&str]) -> bool {
        is_serve_command(args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn preview_child_command_is_recognised() {
        let name = |args: &[&str]| command_name(args.iter().map(|arg| arg.to_string()));
        assert_eq!(name(&["preview:render"]).as_deref(), Some("preview:render"));
        assert_eq!(name(&["-q", "preview:render"]).as_deref(), Some("preview:render"));
        assert_eq!(name(&[]), None);
        assert!(!check(&["preview:render"]));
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
