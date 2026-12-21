use laravel::console::command;

use crate::services::preview;

/// Proses anak preview admin: baca satu permintaan JSON dari stdin, render, tulis hasilnya ke
/// stdout. Dijalankan oleh server, bukan oleh orang; tidak menyentuh database (lihat `booted`
/// di `app.rs`).
#[command("preview:render", hide = true)]
pub async fn preview_render() -> laravel::Result<()> {
    preview::run_child_stdio().map_err(|e| laravel::Error::msg(format!("preview:render: {e}")))
}
