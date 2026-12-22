use laravel::Application;
use laravel::foundation::ApplicationBuilder;

pub const TEST_DISCORD_SECRET_KEY: [u8; 32] = [42u8; 32];

pub fn create() -> Application {
    configure().create()
}

pub fn configure() -> ApplicationBuilder {
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&TEST_DISCORD_SECRET_KEY);
    let pub_key_hex = hex::encode(signing_key.verifying_key().as_bytes());

    crate::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_DEBUG", "true"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "memory"),
            ("DISCORD_BOT_TOKEN", "test-bot-token"),
            ("DISCORD_APPLICATION_ID", "1583642823926882326"),
            ("DISCORD_PUBLIC_KEY", pub_key_hex.as_str()),
            ("DISCORD_ENABLE_GATEWAY", "false"),
            ("BOT_OPEN_ACCESS", "false"),
            ("BOOTSTRAP_ADMIN_DISCORD_ID", "809545341077946398"),
            ("ADMIN_PASSWORD", "test-admin-pw"),
            ("TRUSTED_PROXIES", ""),
            ("TELEGRAM_BOT_TOKEN", ""),
            // Most tests check the Indonesian texts; tests/language.rs covers both.
            ("DEFAULT_LANGUAGE", "id"),
        ])
        .refresh_database()
}
