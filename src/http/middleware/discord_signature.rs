use laravel::config::Section;
use laravel::http::{Next, Request, Response, middleware};

use crate::config::services::BotSettings;
use crate::services::discord::verify_discord_signature;

/// Verifies Discord's mandatory Ed25519 signature (`X-Signature-Ed25519` + `X-Signature-Timestamp`).
/// Discord rejects any Interactions Endpoint URL that fails to return 401 on invalid signatures.
#[middleware]
pub async fn verify_discord_request(
    settings: Section<BotSettings>,
    mut request: Request,
    next: Next,
) -> laravel::Result<Response> {
    let pub_key = settings.public_key.trim();
    if pub_key.is_empty() {
        laravel::abort!(500, "DISCORD_PUBLIC_KEY belum dikonfigurasi");
    }

    request.load_input().await?;
    let sig = request
        .header("x-signature-ed25519")
        .unwrap_or("");
    let ts = request
        .header("x-signature-timestamp")
        .unwrap_or("");
    let raw = request.content().map_or(&[][..], |v| v.as_ref());

    if sig.is_empty() || ts.is_empty() || !verify_discord_signature(pub_key, sig, ts, raw) {
        laravel::abort!(401, "Invalid Discord Ed25519 signature");
    }

    Ok(next.run(request).await)
}
