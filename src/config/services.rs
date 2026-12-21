use laravel::config::Section;

#[derive(Clone, Section)]
pub struct BotSettings {
    /// Discord Bot Token (Bot tab in Discord Developer Portal).
    #[env("DISCORD_BOT_TOKEN", default = "")]
    pub token: String,

    /// Discord Application ID (General Information tab).
    #[env("DISCORD_APPLICATION_ID", default = "")]
    pub application_id: String,

    /// Discord Ed25519 Public Key (hex) used to verify `POST /webhook/discord` signatures.
    #[env("DISCORD_PUBLIC_KEY", default = "")]
    pub public_key: String,

    /// Optional Guild ID for instant slash-command registration (empty = global commands).
    #[env("DISCORD_GUILD_ID", default = "")]
    pub guild_id: String,

    /// Optionally spawn the Discord Gateway WebSocket listener inside the web server process.
    #[env("DISCORD_ENABLE_GATEWAY", default = false)]
    pub enable_gateway: bool,

    /// When true, any Discord user can use the bot without being whitelisted first.
    #[env("BOT_OPEN_ACCESS", default = false)]
    pub open_access: bool,

    /// Discord user ID (snowflake string) automatically granted admin privileges on startup.
    #[env("BOOTSTRAP_ADMIN_DISCORD_ID", default = "")]
    pub bootstrap_admin_discord_id: String,

    /// Shared password for the Web Admin Panel at /admin.
    #[env("ADMIN_PASSWORD", default = "admin123")]
    pub admin_password: String,
}
