//! Lokasi file yang sudah dikirim bot, netral platform: disimpan di `generation_logs` supaya admin
//! bisa mengunduhnya lagi. Modul ini tidak mengenal platform mana pun; isi `file_ref` hanya
//! dimengerti adaptor yang membuatnya.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct StoredFile {
    /// Adaptor yang mengirim file ini, misalnya `discord`.
    pub platform: String,
    /// Cara adaptor itu menemukan file-nya lagi.
    pub file_ref: Value,
    pub filename: String,
    /// Ukuran dalam byte.
    pub size: i64,
}
