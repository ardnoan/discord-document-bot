//! Platform asal seorang user, dan kunci user yang disimpan di database.
//!
//! Kolom `discord_user_id` berisi kunci ini: ID polos untuk Discord (seperti sejak awal), dan
//! `tg:<id>` untuk Telegram. Jadi akun kedua platform tidak mungkin tertukar, dan data lama tetap
//! berlaku. Hanya modul ini yang mengerti format kuncinya.

const TELEGRAM_PREFIX: &str = "tg:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Discord,
    Telegram,
}

impl Platform {
    /// Platform pemilik kunci user.
    pub fn of(key: &str) -> Self {
        if key.starts_with(TELEGRAM_PREFIX) {
            Self::Telegram
        } else {
            Self::Discord
        }
    }

    /// Nilai di formulir admin dan `file_platform`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discord => "discord",
            Self::Telegram => "telegram",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Self::Discord, Self::Telegram]
            .into_iter()
            .find(|platform| platform.as_str() == value.trim())
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Discord => "Discord",
            Self::Telegram => "Telegram",
        }
    }

    /// Kunci user untuk ID di platform ini.
    pub fn key(self, id: &str) -> String {
        match self {
            Self::Discord => id.to_string(),
            Self::Telegram => format!("{TELEGRAM_PREFIX}{id}"),
        }
    }

    /// ID asli di platformnya, tanpa awalan.
    pub fn id_of(key: &str) -> &str {
        key.strip_prefix(TELEGRAM_PREFIX).unwrap_or(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_tell_platforms_apart() {
        assert_eq!(Platform::Discord.key("809"), "809");
        assert_eq!(Platform::Telegram.key("809"), "tg:809");
        for platform in [Platform::Discord, Platform::Telegram] {
            let key = platform.key("809545341077946398");
            assert_eq!(Platform::of(&key), platform);
            assert_eq!(Platform::id_of(&key), "809545341077946398");
            assert_eq!(Platform::parse(platform.as_str()), Some(platform));
        }
        assert_eq!(Platform::parse("whatsapp"), None);
    }
}
