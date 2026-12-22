use laravel::http::{Next, Request, Response, middleware};

use crate::domain::lang::{self, Lang};

/// Holds the language chosen with the EN/ID buttons. A cookie, so it outlives a logout.
pub const LANGUAGE_COOKIE: &str = "docbot_language";

/// Answers each page in the visitor's language.
#[middleware]
pub async fn use_language(request: Request, next: Next) -> laravel::Result<Response> {
    let chosen = request
        .cookie(LANGUAGE_COOKIE)
        .and_then(|code| Lang::parse(&code));
    Ok(lang::scope(chosen.unwrap_or_else(lang::default), next.run(request)).await)
}
