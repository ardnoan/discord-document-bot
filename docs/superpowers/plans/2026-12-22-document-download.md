# Unduh Ulang Dokumen — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Dokumen yang sudah dikirim bisa diunduh lagi dari admin, lewat lokasi pesannya di Discord.

**Architecture:** Fungsi kirim file di `DiscordClient` mengembalikan `SentFile` dari balasan Discord.
`record_upload_timing` menyimpannya sebagai `StoredFile` netral platform di `generation_logs`. Route
unduh meminta URL lampiran terbaru, lalu mengalihkan browser ke CDN Discord.

**Tech Stack:** Rust, laravel-rust 0.4, reqwest, SQLite (test) / PostgreSQL (produksi).

**Spec:** `docs/superpowers/specs/2026-12-22-document-download-design.md`

## Global Constraints

- Migrasi aditif `database/migrations/2026_12_22_000001_add_file_location_to_generation_logs.rs`:
  `filename` string, `file_size` big integer, `file_platform` string, `file_ref` text. Semua nullable.
- `file_ref` Discord = `{"channel_id":"…","message_id":"…","attachment_id":"…"}`,
  `file_platform = "discord"`.
- Gagal mencatat lokasi → `WARN`, Create Doc tetap berhasil.
- Pengalihan hanya ke `https` dengan host persis `cdn.discordapp.com` atau `media.discordapp.net`.
- Pesan gagal persis seperti di spec bagian 3. File tidak pernah lewat memori server saat diunduh.
- `src/services/stored_file.rs` tidak meng-import `crate::services::discord`.
- Slash command tidak berubah.

## Review Focus

- Balasan Discord sukses tapi JSON-nya tidak lengkap: dokumen tetap selesai, tanpa lokasi.
- Pesan masih ada tapi lampirannya sudah dihapus: pesan "sudah dihapus", bukan error umum.
- Log lama (semua kolom NULL) dan log error: halaman Log dan dashboard tetap tampil.
- ID log tidak ada, atau `file_ref` rusak: flash, bukan 500.
- URL dari Discord dengan host mirip (`cdn.discordapp.com.evil.test`) ditolak.

---

### Task 1: Server Discord tiruan dan alur Create Doc dari awal sampai akhir

**Files:** `src/services/discord.rs` (alamat API bisa diganti), `tests/support/fake_discord.rs` (baru),
`tests/e2e_bot_flow.rs`

**Interfaces — Produces:** `DiscordClient::with_api_base(token, application_id, base) -> Self`; semua
URL memakai basis itu. Produksi tetap `https://discord.com/api/v10` dan tidak bisa diubah lewat env.

- [ ] Test: `create_doc_button_delivers_public_file_end_to_end`. Klik Create Doc, jalankan
  `run_deferred_job` ke server tiruan → satu followup multipart tanpa flags 64 berisi `%PDF`, lalu
  PATCH `@original` "Dokumen selesai ✓…", draft `completed`.
- [ ] Test: `create_doc_upload_failure_offers_retry_end_to_end`. Upload dibalas 500 → draft kembali
  ke status semula, `@original` berisi tombol `create_doc:<id>`, dan percobaan kedua berhasil.
- [ ] Test: `slash_and_gateway_create_doc_deliver_end_to_end`.
- [ ] Implementasi basis API, jalankan `cargo test`, commit
  `test: alur Create Doc diuji sampai file terkirim`.

### Task 2: Catat lokasi file

**Files:** migrasi baru, `src/services/stored_file.rs` (baru), `src/services/discord.rs`,
`src/services/bot_handler.rs`, `src/services/doc_service.rs` (`record_upload_timing`)

**Interfaces — Produces:**
- `pub struct StoredFile { pub platform: String, pub file_ref: serde_json::Value, pub filename: String, pub size: i64 }`
- `pub struct SentFile { pub channel_id: String, pub message_id: String, pub attachment_id: String }`
- ketiga fungsi kirim file → `Result<Option<SentFile>>` (`None` kalau balasan tidak terbaca).

- [ ] Test: lokasi tersimpan untuk ketiga jalur; balasan tanpa `attachments` → kolom NULL dan draft
  tetap `completed`.
- [ ] Implementasi, `cargo test`, commit `feat: catat lokasi dokumen yang dikirim`.

### Task 3: Tombol Unduh di admin

**Files:** `src/http/handlers/admin.rs`, `src/routes/web.rs`, `resources/views/admin/logs.html`,
`resources/views/admin/dashboard.html`, `src/services/discord.rs` (error bertipe untuk 403/404)

**Interfaces — Produces:** `GET /admin/logs/{id}/download` → 302.

- [ ] Test: berhasil → 302 ke URL CDN; 404 pesan; lampiran hilang; 403; error jaringan; host asing;
  log tanpa lokasi; `file_ref` rusak; tanpa login → halaman login.
- [ ] Test: Log dan dashboard menampilkan "Unduh" / "Tidak tercatat" / kosong sesuai spec bagian 4.
- [ ] Implementasi, `cargo test`, screenshot 1280 dan 375, commit
  `feat: unduh ulang dokumen dari admin`.
