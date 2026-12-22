//! Which language people read: English or Indonesian.
//!
//! Each request, message or button press runs inside [`scope`], so texts further down pick the
//! right language with [`tr!`](crate::domain::lang::tr) or [`pick`] without passing it along.
//! Work moved to another task or thread has to take [`current`] with it.

use std::cell::Cell;
use std::future::Future;
use std::ops::Deref;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    #[default]
    En,
    Id,
}

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Id => "id",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "en" | "english" => Some(Self::En),
            "id" | "indonesia" | "indonesian" => Some(Self::Id),
            _ => None,
        }
    }

    /// The language's name in that language.
    pub fn name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Id => "Bahasa Indonesia",
        }
    }
}

/// For everyone who has not chosen (`DEFAULT_LANGUAGE`). Unit tests check the Indonesian texts.
static DEFAULT: AtomicU8 = AtomicU8::new(if cfg!(test) { 1 } else { 0 });

pub fn set_default(lang: Lang) {
    DEFAULT.store(u8::from(lang == Lang::Id), Ordering::Relaxed);
}

pub fn default() -> Lang {
    match DEFAULT.load(Ordering::Relaxed) {
        0 => Lang::En,
        _ => Lang::Id,
    }
}

tokio::task_local! {
    static CURRENT: Cell<Lang>;
}

/// Runs `work` in `lang`, until [`set`] changes it.
pub async fn scope<F: Future>(lang: Lang, work: F) -> F::Output {
    CURRENT.scope(Cell::new(lang), work).await
}

/// [`scope`] for work on a thread.
pub fn sync_scope<T>(lang: Lang, work: impl FnOnce() -> T) -> T {
    CURRENT.sync_scope(Cell::new(lang), work)
}

/// The language of the running [`scope`], or the default outside one.
pub fn current() -> Lang {
    CURRENT.try_with(Cell::get).unwrap_or_else(|_| default())
}

/// Changes the language of the running [`scope`]; does nothing outside one.
pub fn set(lang: Lang) {
    let _ = CURRENT.try_with(|current| current.set(lang));
}

/// The text in the current language.
pub fn pick<'a>(en: &'a str, id: &'a str) -> &'a str {
    match current() {
        Lang::En => en,
        Lang::Id => id,
    }
}

/// `format!` in the current language: `tr!("{n} photos", "{n} foto")`.
macro_rules! tr {
    ($en:literal, $id:literal $(, $($arg:tt)*)?) => {
        match $crate::domain::lang::current() {
            $crate::domain::lang::Lang::En => format!($en $(, $($arg)*)?),
            $crate::domain::lang::Lang::Id => format!($id $(, $($arg)*)?),
        }
    };
}
pub(crate) use tr;

/// A constant text. It reads as the current language wherever a `&str` or `Display` is wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Text {
    pub en: &'static str,
    pub id: &'static str,
}

impl Text {
    /// Whether `shown` is this text, in any language.
    pub fn is(&self, shown: &str) -> bool {
        shown == self.en || shown == self.id
    }
}

impl Deref for Text {
    type Target = str;

    fn deref(&self) -> &str {
        pick(self.en, self.id)
    }
}

impl std::fmt::Display for Text {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self)
    }
}

impl From<Text> for String {
    fn from(text: Text) -> Self {
        text.to_string()
    }
}

impl PartialEq<Text> for String {
    fn eq(&self, text: &Text) -> bool {
        **text == **self
    }
}

impl Serialize for Text {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO: Text = Text { en: "Hello", id: "Halo" };

    #[tokio::test]
    async fn texts_follow_the_scope() {
        let n = 3;
        scope(Lang::En, async {
            assert_eq!(tr!("{n} photos", "{n} foto"), "3 photos");
            assert_eq!(HELLO.to_string(), "Hello");
            set(Lang::Id);
            assert_eq!(tr!("{} photos", "{} foto", n), "3 foto");
            assert_eq!(&*HELLO, "Halo");
            assert!(HELLO.is("Hello") && HELLO.is("Halo") && !HELLO.is("Hai"));
            let lang = current();
            let on_thread = tokio::task::spawn_blocking(move || {
                sync_scope(lang, || pick("photo", "foto").to_string())
            });
            assert_eq!(on_thread.await.unwrap(), "foto");
        })
        .await;
    }

    #[test]
    fn codes_are_parsed() {
        assert_eq!(Lang::parse(" EN "), Some(Lang::En));
        assert_eq!(Lang::parse("Indonesia"), Some(Lang::Id));
        assert_eq!(Lang::parse("fr"), None);
        assert_eq!(Lang::default(), Lang::En);
    }
}
