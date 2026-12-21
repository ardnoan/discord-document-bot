use laravel::http::{Next, Request, Response, middleware};
use laravel::prelude::*;

/// Ensures the browser has an authenticated admin session.
#[middleware]
pub async fn require_admin(request: Request, next: Next) -> laravel::Result<Response> {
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
