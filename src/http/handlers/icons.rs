//! Ikon web app untuk tab browser dan layar utama HP. Isinya logo di `layouts/crab.html`, dan ikut
//! di dalam binary supaya paket release tidak perlu folder tambahan.

use laravel::prelude::*;

fn icon(kind: &'static str, bytes: &'static [u8]) -> Response {
    bytes
        .into_response()
        .with_header("content-type", kind)
        .with_header("cache-control", "public, max-age=604800")
}

pub async fn favicon_svg() -> Response {
    icon(
        "image/svg+xml",
        include_bytes!("../../../resources/icons/favicon.svg"),
    )
}

/// Also `/favicon.ico`, which browsers ask for on their own; they go by the content type.
pub async fn favicon_png() -> Response {
    icon(
        "image/png",
        include_bytes!("../../../resources/icons/favicon.png"),
    )
}

pub async fn icon_180() -> Response {
    icon(
        "image/png",
        include_bytes!("../../../resources/icons/icon-180.png"),
    )
}

pub async fn icon_510() -> Response {
    icon(
        "image/png",
        include_bytes!("../../../resources/icons/icon-510.png"),
    )
}
