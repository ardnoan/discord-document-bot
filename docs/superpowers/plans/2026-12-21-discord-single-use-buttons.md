# Tombol Discord Sekali Pakai — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Setiap klik tombol bot mengganti pesan asalnya, sehingga tombol lama tidak bisa ditekan
lagi. Create Doc tidak bisa terpanggil dua kali.

**Architecture:**
- `handle_component` dan `handle_modal_submit` di `src/services/bot_handler.rs` membalas sukses
  dengan `discord::update_message_response` (type 7). Respons ini sudah ada sejak commit 0a90376.
- Create Doc membalas type 7 "Sedang menyusun dokumen…", dan `DeferredJob` mengedit pesan
  `@original` milik interaksi itu.
- Pengecualian hanya untuk pilihan dari menu `!start` non-ephemeral.

**Tech Stack:** Rust, laravel-rust 0.4, Discord interactions API.

**Spec:** `docs/superpowers/specs/2026-12-21-discord-single-use-buttons-design.md`

## Global Constraints

- Sukses → type 7 dengan komponen langkah berikutnya (boleh array kosong).
- Error atau validasi gagal → type 4 ephemeral, tanpa menyentuh pesan asal.
- Teks Create Doc sementara: `Sedang menyusun dokumen…`.
- Kalau Create Doc gagal: pesan error + tombol `ButtonDef::success("Coba lagi", "create_doc")`.
- Pilihan `pilih_dokumen` dari pesan non-ephemeral tetap type 4. Dari pesan ephemeral tetap
  type 7 (sudah ada).
- Tidak ada perubahan pada `slash_commands_definition`.

## Review Focus

- Create Doc gagal setelah pesan diganti: user tetap mendapat tombol "Coba lagi", tidak terjebak
  tanpa tombol.
- Klik tombol saat tidak ada draft aktif: balasan ephemeral, dan pesan asal tidak hilang.
- Modal submit dengan isian wajib yang kosong atau tidak valid: error ephemeral, dan tombol "Isi
  data" tetap ada di pesan asal.

---

### Task 1: Tombol sekali pakai

**Files:**
- Modify: `src/services/bot_handler.rs` (`handle_component`, `handle_modal_submit`, cabang `create_doc` pada komponen, `run_deferred_job`/`DeferredJob`)
- Modify: `src/services/discord.rs` (konstanta atau helper jika perlu, misalnya edit `@original` dengan komponen untuk tombol "Coba lagi")
- Test: `tests/e2e_bot_flow.rs`

**Interfaces:**
- Consumes: `discord::update_message_response(content, rows) -> Value` (type 7),
  `DiscordInteraction::from_ephemeral_message()`.
- Produces: `DeferredJob` untuk Create Doc dari tombol yang mengedit `@original` dan, kalau
  gagal, menyertakan tombol "Coba lagi".

- [ ] **Step 1:** Tulis e2e `component_buttons_replace_their_message`.
  - Mulai draft v1 lewat select.
  - Tekan `next_section`/`prev_section`/skip sesuai alur tipe guided buatan test (pakai pola
    `later_step_prompts_keep_version_and_template`).
  - Setiap balasan sukses punya `type == 7`.
  - Tombol saat tidak ada draft → `type == 4` dengan flags 64.
- [ ] **Step 2:** Tulis e2e `modal_submit_from_button_updates_message`. Submit valid → `type == 7`;
  submit isian wajib kosong → `type == 4` ephemeral.
- [ ] **Step 3:** Tulis e2e `create_doc_button_replaces_message_and_defers`.
  - Tombol `create_doc` dengan foto siap → `type == 7`, tanpa komponen, konten berisi `Sedang
    menyusun dokumen`, dan outcome punya `deferred` job.
  - Validasi gagal → `type == 4`.
  - Tambahkan unit test untuk pesan gagal yang berisi tombol `create_doc` "Coba lagi".
- [ ] **Step 4:** Tulis e2e `public_start_menu_choice_stays_type_4`. Pilihan dari pesan tanpa flags
  64 → `type == 4`. Test lama yang setara sudah ada; cukup pastikan tetap lulus.
- [ ] **Step 5:** Jalankan test. Hasil yang benar: FAIL (balasan sekarang type 4 / type 5).
- [ ] **Step 6:** Implementasi sesuai Global Constraints. Slash command `/create_doc` (bukan
  tombol) tetap memakai deferred type 5 seperti sekarang.
- [ ] **Step 7:** Jalankan `cargo test`. Hasil yang benar: semua PASS.
- [ ] **Step 8:** Commit `fix: tombol Discord sekali pakai dengan mengganti pesan asal`.
