use laravel::prelude::*;

use crate::http::handlers::webhook;
use crate::http::middleware::discord_signature::verify_discord_request;

pub fn routes(route: &mut Router) {
    route.get("/health", webhook::health);
    route.middleware(verify_discord_request).group(|route| {
        route.post("/webhook/discord", webhook::discord_interactions);
    });
}
