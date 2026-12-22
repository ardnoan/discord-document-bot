use laravel::config::Section;
use laravel::http::MiddlewareConfig;

use crate::domain::lang::Text;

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

    /// Telegram bot token from @BotFather. Empty = no Telegram bot. Telegram users always need the
    /// whitelist, whatever `BOT_OPEN_ACCESS` says.
    #[env("TELEGRAM_BOT_TOKEN", default = "")]
    pub telegram_token: String,

    /// Shared password for the Web Admin Panel at /admin.
    #[env("ADMIN_PASSWORD", default = "")]
    pub admin_password: String,

    /// Language of the web admin and the bot for people who have not chosen one: `en` or `id`.
    #[env("DEFAULT_LANGUAGE", default = "en")]
    pub default_language: String,

    /// Reverse proxies whose `X-Forwarded-*` headers are trusted: comma-separated IPs/CIDRs or `*`.
    /// Empty = trust no proxy (direct hosting such as Wispbyte); `*` behind Render / Koyeb.
    #[env("TRUSTED_PROXIES", default = "")]
    pub trusted_proxies: String,
}

/// Shown on the login page and logged at boot while `ADMIN_PASSWORD` is unsafe.
pub const WEAK_ADMIN_PASSWORD_MESSAGE: Text = Text {
    en: "ADMIN_PASSWORD is not safe, so /admin login is locked. Set an ADMIN_PASSWORD of at least 12 characters in Environment.",
    id: "ADMIN_PASSWORD belum aman, login /admin dikunci. Atur ADMIN_PASSWORD minimal 12 karakter di Environment.",
};

const MIN_ADMIN_PASSWORD_CHARS: usize = 12;

/// Old default and `.env.example` placeholder, never accepted even if long enough.
const KNOWN_WEAK_ADMIN_PASSWORDS: [&str; 2] = ["admin123", "change-me-strong-password"];

/// True when `ADMIN_PASSWORD` must not be usable for login: empty, a known default,
/// or shorter than 12 characters (after trimming surrounding whitespace).
pub fn admin_password_is_weak(password: &str) -> bool {
    let password = password.trim();
    KNOWN_WEAK_ADMIN_PASSWORDS.contains(&password)
        || password.chars().count() < MIN_ADMIN_PASSWORD_CHARS
}

/// Splits `TRUSTED_PROXIES` on commas, trimming each entry and dropping empty ones.
pub fn parse_trusted_proxies(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|proxy| !proxy.is_empty())
        .map(String::from)
        .collect()
}

/// The first entry of `TRUSTED_PROXIES` that laravel-rust rejects (not `*`, an IP address,
/// or a network such as `10.0.0.0/8`), or `None` when the whole list is accepted.
/// Uses the framework's own parser, so it accepts exactly what `try_trust_proxies` accepts.
pub fn invalid_trusted_proxy(proxies: &[String]) -> Option<String> {
    let accepts = |proxies: &[String]| {
        MiddlewareConfig::default()
            .try_trust_proxies(proxies)
            .is_ok()
    };
    if accepts(proxies) {
        return None;
    }
    proxies
        .iter()
        .find(|proxy| !accepts(std::slice::from_ref(proxy)))
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::{admin_password_is_weak, invalid_trusted_proxy, parse_trusted_proxies};

    #[test]
    fn weak_admin_passwords_are_rejected() {
        assert!(admin_password_is_weak(""));
        assert!(admin_password_is_weak("   "));
        assert!(admin_password_is_weak("admin123"));
        assert!(admin_password_is_weak("  admin123  "));
        assert!(admin_password_is_weak("change-me-strong-password"));
        assert!(admin_password_is_weak("short-pw-11"));
        assert!(!admin_password_is_weak("test-admin-pw"));
        assert!(!admin_password_is_weak("abcdefghijkl"));
    }

    #[test]
    fn trusted_proxies_are_parsed() {
        assert!(parse_trusted_proxies("").is_empty());
        assert!(parse_trusted_proxies(" , ").is_empty());
        assert_eq!(
            parse_trusted_proxies(" 10.0.0.0/8 , ,*"),
            ["10.0.0.0/8", "*"]
        );
    }

    #[test]
    fn invalid_trusted_proxies_are_detected() {
        let check = |proxies: &[&str]| {
            invalid_trusted_proxy(&proxies.iter().map(|p| p.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(check(&["10.0.0.0/8", "*"]), None);
        assert_eq!(check(&["192.168.1.1"]), None);
        assert_eq!(
            check(&["10.0.0.0/8;10.1.0.0/16"]).as_deref(),
            Some("10.0.0.0/8;10.1.0.0/16")
        );
        assert_eq!(check(&["bad", "*"]).as_deref(), Some("bad"));
        assert_eq!(check(&[]), None);
    }
}
