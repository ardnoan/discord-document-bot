use laravel::cookie::Cookie;
use laravel::prelude::*;

use crate::domain::lang::Lang;
use crate::http::middleware::language::LANGUAGE_COOKIE;

#[laravel::input]
struct LanguageInput {
    language: String,
}

/// Remembers the language and returns to the page the button was on.
pub async fn choose(request: Request) -> laravel::Result<Response> {
    let form = request.parse::<LanguageInput>()?;
    let lang = Lang::parse(&form.language).or_abort(422)?;
    Ok(Redirect::back()
        .with_cookie(Cookie::new(LANGUAGE_COOKIE, lang.code()).forever())
        .into_response())
}
