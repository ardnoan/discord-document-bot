use laravel::http::{Next, Request, Response, middleware};
use laravel::prelude::*;

use crate::config::services::{BotSettings, admin_password_is_weak};

/// Ensures the browser has an authenticated admin session.
///
/// While the configured `ADMIN_PASSWORD` is weak the panel stays locked, even for sessions that
/// logged in before.
#[middleware]
pub async fn require_admin(request: Request, next: Next) -> laravel::Result<Response> {
    if admin_password_is_weak(&laravel::config().section::<BotSettings>().admin_password) {
        return Ok(Redirect::to("/admin/login").into_response());
    }

    let is_authed = request
        .session()
        .ok()
        .and_then(|s| s.get::<bool>("admin_authed"))
        .unwrap_or(false);

    if !is_authed {
        return Ok(Redirect::to("/admin/login").into_response());
    }

    Ok(next.run(request).await)
}
