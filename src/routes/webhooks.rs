use laravel::prelude::*;

use crate::http::handlers::{icons, webhook};
use crate::http::middleware::discord_signature::verify_discord_request;

pub fn routes(route: &mut Router) {
    route.get("/health", webhook::health);
    // Outside the `web` routes: public, and no session (a database query) for every icon.
    route.get("/favicon.ico", icons::favicon_png);
    route.get("/icons/favicon.svg", icons::favicon_svg);
    route.get("/icons/favicon.png", icons::favicon_png);
    route.get("/icons/icon-180.png", icons::icon_180);
    route.get("/icons/icon-510.png", icons::icon_510);
    route.middleware(verify_discord_request).group(|route| {
        route.post("/webhook/discord", webhook::discord_interactions);
    });
}
