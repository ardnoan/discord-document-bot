# Versi Dokumen, Pilihan Template, Nama File, dan D2P v2 — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Versi dokumen yang bisa diaktifkan atau dinonaktifkan, beberapa template aktif per versi
yang dipilih user lewat satu menu di `/start`, pola nama file yang diatur dari admin, waktu WIB,
dan D2P v2 berisi nama pembuat serta tanggal.

**Architecture:**
- Versi = baris `doc_types` dengan kolom `family` dan `version`. Template punya `label`, dan
  sesi menyimpan `template_id`.
- Logika baru (waktu WIB, nama file, katalog pilihan, memulai sesi dari pilihan) berada di modul
  yang **tidak** meng-import `crate::services::discord`, supaya bisa dipakai adaptor Telegram
  nanti.
- Discord hanya merender katalog sebagai string select dan meneruskan pilihan ke inti.

**Tech Stack:** Rust 2024, laravel-rust 0.4 (query builder `db::table`, migrations,
`#[laravel::test]`), chrono, Typst, minijinja.

**Spec:** `docs/superpowers/specs/2026-12-21-doc-versions-and-templates-design.md`

## Global Constraints

- **Migrasi:** hanya aditif. Satu file migrasi baru:
  `database/migrations/2026_12_21_000001_add_doc_versions_and_template_choice.rs`.
  Harus jalan di PostgreSQL (produksi) dan SQLite (test).
- **WIB = UTC+7** (offset tetap).

  | Dipakai di | Tanggal | Jam |
  |---|---|---|
  | Isi dokumen | `21/12/2026` | `14:19` |
  | Nama file | `21-12-2026` | `14-19` |

  - `generated_at = "21/12/2026 14:19 WIB"`, `generated_date = "21/12/2026"`,
    `generated_time = "14:19"`.
- **Placeholder nama file:** `{slug}` `{versi}` `{template}` `{tanggal}` `{jam}` `{pembuat}`
  `{username}`, plus kunci isian.
  - `{date}` lama = `{tanggal}-{jam}`.
  - Default pola: `{slug}-{tanggal}-{jam}`.
  - Sanitasi nama file yang ada dipertahankan.
- **ID pilihan:** `pilih:<doc_type_id>:<template_id>`, maksimal 64 byte.
  - Label: `<nama> v<versi> · <label template>`, maksimal 100 karakter.
  - Maksimal 25 opsi; kalau lebih, potong dan log `WARN`.
  - `custom_id` select: `pilih_dokumen`.
- **Label template D2P:**
  - Template Typst aktif terbaru milik `d2p` = "Foto saja (3 per halaman)".
  - Template awal untuk tipe dokumen baru = "Standar".
  - Template v2 = "Nama + tanggal".
- **Versi baru dari "Buat versi baru":** slug `<family>-v<n>`, **nonaktif**, semua template
  aktifnya disalin bersama labelnya.
- **D2P v2:**
  - family `d2p`, version 2, slug `d2p-v2`, nama "D2P (Document to Production)", aktif,
    `pdf`/`free`;
  - schema dari `resources/templates/d2p_schema.yaml`.
  - Dibuat oleh **migrasi** (sekali), hanya kalau `doc_types` tidak kosong dan belum ada slug
    `d2p-v2` atau (family `d2p`, versi 2).
  - Di database kosong, **seeder** yang membuat v1 dan v2.
- **Modul inti tanpa unsur Discord:** `src/domain/clock.rs` dan `src/services/catalog.rs` tidak
  boleh meng-import `crate::services::discord`.
  - Identitas user di API inti bernama `user_key: &str`. Saat ini isinya Discord user ID.
- **Data lama tidak boleh rusak:**
  - Sesi lama (`template_id` NULL) tetap bisa jadi dokumen.
  - Tombol lama `start_doc:<slug>` tetap dilayani.
  - Daftar slash command tidak berubah.

## Review Focus

- Dokumen dibuat pukul 17:30 UTC harus bertanggal hari **berikutnya** dalam WIB. Test di Task 1.
- Template pilihan sesi dihapus admin sebelum Create Doc: pakai template aktif terbaru, bukan
  error. Test di Task 3.
- Versi `output_format = docx` yang hanya punya template Typst aktif tidak boleh muncul di menu.
  Test di Task 3.
- Admin menekan "Buat versi baru" dua kali berturut-turut: nomor versi tetap unik (3 lalu 4).
  Bentrok unik menghasilkan pesan flash, bukan error 500. Test di Task 5.
- Tombol lama `start_doc:d2p` saat v1 sudah dinonaktifkan: pesan "Tipe dokumen tidak ditemukan
  atau nonaktif." Test di Task 4.

---

### Task 1: Waktu WIB dan pola nama file

**Files:**
- Create: `src/domain/clock.rs` (+ `pub mod clock;` di `src/domain/mod.rs`)
- Modify: `src/domain/schema.rs:255-295` (`render_filename`)
- Modify: `src/services/doc_service.rs:314-370` (context waktu dan nama file)
- Modify: `src/services/typst_gen.rs`, `src/services/docx_gen.rs` (tambah input `generated_time`)
- Modify: `resources/templates/d2p_schema.yaml` (`filename_template: "{slug}-{tanggal}-{jam}"`)

**Interfaces:**
- Produces:
  - `pub struct DocTimestamp { pub date_display: String, pub time_display: String, pub date_file: String, pub time_file: String }`
  - `pub fn wib_timestamp(utc: chrono::DateTime<chrono::Utc>) -> DocTimestamp`
  - `pub struct FilenameVars<'a> { pub slug: &'a str, pub versi: i32, pub template: &'a str, pub ts: &'a DocTimestamp, pub pembuat: &'a str, pub username: &'a str }`
  - `DocSchema::render_filename(&self, vars: &FilenameVars, fields: &BTreeMap<String, String>, ext: &str) -> String`
  - `DocumentRenderContext.generated_time: String`

- [ ] **Step 1:** Tulis unit test `wib_timestamp_formats_and_crosses_midnight` di `clock.rs`.
  - `2026-12-21T07:19Z` → `("21/12/2026", "14:19", "21-12-2026", "14-19")`.
  - `2026-12-21T17:30Z` → `date_display == "22/12/2026"` dan `time_display == "00:30"`.
- [ ] **Step 2:** Tulis unit test `filename_placeholders_render` di `schema.rs`.
  - Pola `{slug}-v{versi}-{template}-{tanggal}-{jam}-{pembuat}`, dengan `slug = "d2p-v2"`,
    `versi = 2`, `pembuat = "Ardi Noan"`, dan `template = "Nama + tanggal"` →
    `d2p-v2-v2-Nama-tanggal-21-12-2026-14-19-Ardi-Noan.pdf`.
  - `{date}` → `21-12-2026-14-19`.
  - Tanpa pola → `d2p-21-12-2026-14-19.pdf`.
  - Perbarui test lama di `schema.rs` (sekitar baris 344 dan 376) ke signature baru.
- [ ] **Step 3:** Jalankan `cargo test --lib`. Hasil yang benar: FAIL (fungsi dan signature
  belum ada).
- [ ] **Step 4:** Implementasi `clock.rs` dan `render_filename` baru.
  - Placeholder isian diganti sebelum placeholder yang tidak dikenal dibuang, seperti sekarang.
  - Hapus pemakaian `Utc::now()` di `schema.rs`; waktu datang dari `FilenameVars.ts`.
- [ ] **Step 5:** Di `doc_service.rs`, buat satu `DocTimestamp` per dokumen dan isi
  `generated_at`, `generated_date`, `generated_time`.
  - Bangun `FilenameVars` dengan `versi` dan `template` dari versi dan template yang dipakai.
    Sampai Task 2 selesai, pakai `versi = 1` dan `template = filename`.
  - Hapus entri `date_only` lama, tapi kunci `generated_by`, `author`, `discord_id`, `username`
    tetap disediakan.
  - Tambahkan `generated_time` ke input Typst (`typst_gen.rs`) dan scalar DOCX (`docx_gen.rs`).
- [ ] **Step 6:** Jalankan `cargo test`. Hasil yang benar: semua PASS. Sesuaikan assertion nama
  file atau tanggal di e2e lama kalau ada, dan sebutkan di laporan.
- [ ] **Step 7:** Commit `feat: waktu WIB dan placeholder nama file dokumen`.

### Task 2: Migrasi versi, label, template pilihan, dan D2P v2

**Files:**
- Create: `database/migrations/2026_12_21_000001_add_doc_versions_and_template_choice.rs`
- Create: `resources/templates/d2p_v2.typ`
- Modify: `src/services/doc_service.rs` (struct `DocTypeRow` + `family: Option<String>, version: i32`; `DocTemplateRow` + `label: Option<String>`; `DocSessionRow` + `template_id: Option<i64>`, semua query `select` terkait)
- Modify: `src/services/bot_handler.rs:1575` (`save_new_template`) dan semua pemanggilnya (`bot_handler.rs:1503`, `admin.rs:511,521,681,733`)
- Modify: `src/services/seeder.rs`
- Test: `tests/e2e_bot_flow.rs`

**Interfaces:**
- Produces:
  - Kolom `doc_types.family`, `doc_types.version`, `doc_templates.label`,
    `doc_sessions.template_id`.
  - `pub const STARTER_D2P_V2_TYPST: &str` (include_str dari `d2p_v2.typ`) di `seeder.rs`.
  - `pub async fn save_new_template(doc_type_id: i64, filename: &str, tpl_format: &str, label: &str, bytes: Vec<u8>) -> Result<(i64, i32)>`.
    Mengembalikan `(template_id, version)` dan hanya menonaktifkan template dengan
    `(doc_type_id, format, label)` yang sama.
  - `pub fn label_from_filename(filename: &str) -> String` (nama tanpa ekstensi).

- [ ] **Step 1:** Tulis e2e `fresh_install_seeds_d2p_v1_and_v2`.
  - Setelah `seeder::ensure_seeded()`, ada slug `d2p` (family `d2p`, versi 1) dan `d2p-v2`
    (family `d2p`, versi 2, aktif, `pdf`).
  - Template aktif v1 berlabel "Foto saja (3 per halaman)" dan template v2 berlabel
    "Nama + tanggal".
  - Memanggil `ensure_seeded()` sekali lagi tidak menambah baris.
- [ ] **Step 2:** Tulis e2e `seeder_keeps_admin_labels`. Ubah label template v1 jadi "Custom",
  jalankan `ensure_seeded()`, label tetap "Custom".
- [ ] **Step 3:** Tulis e2e `upload_replaces_only_same_label`.
  - Pada v1, `save_new_template` dengan label "Foto saja (3 per halaman)" menonaktifkan template
    lama berlabel sama.
  - `save_new_template` dengan label "Lain" membuat dua template aktif.
- [ ] **Step 4:** Jalankan test. Hasil yang benar: FAIL.
- [ ] **Step 5:** Tulis migrasi.
  - Tambah kolom dan isi `family = slug` di baris lama.
  - Unique index `(family, version)`.
  - Buat D2P v2 sesuai Global Constraints, termasuk aturan lewati. Cari cara menjalankan
    update/insert data di dalam `Transaction` migrasi dari sumber laravel-rust.
  - Template v2 disisipkan langsung dengan `version = 1`, `is_active = true`,
    `label = "Nama + tanggal"`, `filename = "d2p_v2.typ"`, `format = "typst"`.
- [ ] **Step 6:** Tulis `d2p_v2.typ`.
  - Isinya: judul `inputs.doc_name`, baris `Dibuat oleh: #inputs.generated_by`, baris
    `Tanggal: #inputs.generated_date #inputs.generated_time WIB`, lalu foto dengan aturan sama
    seperti `d2p_starter.typ`.
  - Tambah unit test di `typst_gen.rs` bahwa template ini ter-compile dengan context contoh.
- [ ] **Step 7:** Ubah seeder.
  - Database kosong: buat v1 + template berlabel, lalu v2 + template.
  - Selalu: isi label NULL sesuai Global Constraints.
- [ ] **Step 8:** Ubah `save_new_template` dan pemanggilnya.
  - Pemanggil web saat ini memberi `label_from_filename`. Task 5 menambah isian label.
  - Template awal di `doc_types_store` diberi label "Standar".
  - Tipe dokumen yang dibuat lewat `doc_types_store` dan `/admin_upload_schema` disimpan dengan
    `family = slug` dan `version = 1`.
  - `/admin_upload_template`: pakai label template aktif terbaru dengan format sama, atau
    `label_from_filename` kalau belum ada.
- [ ] **Step 9:** Jalankan `cargo test`. Hasil yang benar: semua PASS.
- [ ] **Step 10:** Commit `feat: kolom versi, label template, dan D2P v2`.

### Task 3: Katalog pilihan dan sesi dari pilihan (inti netral platform)

**Files:**
- Create: `src/services/catalog.rs` (+ `pub mod catalog;` di `src/services/mod.rs`)
- Modify: `src/services/doc_service.rs:158-175` (pemilihan template)
- Modify: `src/services/bot_handler.rs:768-811` (`start_session_for_slug` dipindah atau dibungkus ke inti)
- Test: unit di `catalog.rs`, e2e di `tests/e2e_bot_flow.rs`

**Interfaces:**
- Consumes: struct baris dari Task 2.
- Produces:
  - `pub struct DocChoice { pub id: String, pub label: String }`
  - `pub fn choice_id(doc_type_id: i64, template_id: i64) -> String`
  - `pub fn parse_choice_id(id: &str) -> Option<(i64, i64)>`
  - `pub fn choice_label(name: &str, version: i32, template_label: &str) -> String`
  - `pub async fn list_choices() -> laravel::Result<Vec<DocChoice>>`
  - `pub enum StartOutcome { Started { doc_type: DocTypeRow, schema: DocSchema, status: &'static str, step_key: Option<String> }, Unavailable }`
  - `pub async fn start_session(user_key: &str, doc_type_id: i64, template_id: Option<i64>) -> laravel::Result<StartOutcome>`
    - Membatalkan draft lama dan menyimpan `template_id`.
    - `Unavailable` kalau versi nonaktif atau tidak ada, atau template tidak aktif atau bukan
      milik versi itu.

- [ ] **Step 1:** Tulis unit test `choice_ids_round_trip_and_fit_telegram`.
  - `parse_choice_id(&choice_id(12, 5)) == Some((12, 5))`.
  - `choice_id(i64::MAX, i64::MAX).len() <= 64`.
  - `parse_choice_id("pilih:x:1") == None`.
- [ ] **Step 2:** Tulis unit test `choice_label_truncates_to_100_chars`.
  - Label yang sangat panjang menghasilkan maksimal 100 karakter (hitung dengan `chars()`).
  - Format normal: `"D2P (Document to Production) v2 · Nama + tanggal"`.
- [ ] **Step 3:** Tulis e2e `catalog_lists_active_version_template_pairs`.
  - Setelah seed, isinya tepat 2 pilihan (v1 dan v2).
  - Setelah v2 dinonaktifkan, tinggal 1.
  - Versi docx yang hanya punya template typst aktif tidak muncul.
  - Dengan 26 kombinasi aktif, hasilnya 25.
- [ ] **Step 4:** Tulis e2e `session_keeps_chosen_template`.
  - `start_session` dengan template v2 menyimpan `template_id`.
  - Template itu dinonaktifkan, lalu `generate_document_for_session` masih memakai `d2p_v2.typ`.
    Cek lewat `GeneratedDocument` atau log template; tambahkan field `template_id` ke
    `GeneratedDocument` kalau perlu.
- [ ] **Step 5:** Tulis e2e `deleted_template_falls_back_to_newest_active`.
  - Hapus template pilihan sesi, lalu generate tetap berhasil memakai template aktif terbaru.
  - Sesi dengan `template_id` NULL juga berhasil.
- [ ] **Step 6:** Jalankan test. Hasil yang benar: FAIL.
- [ ] **Step 7:** Implementasi `catalog.rs`, ganti pemilihan template di `doc_service`, dan buat
  `start_session_for_slug` memanggil `catalog::start_session(user_key, id, None)`.
- [ ] **Step 8:** Jalankan `cargo test`. Hasil yang benar: PASS. Pastikan
  `grep -n "services::discord" src/services/catalog.rs src/domain/clock.rs` kosong.
- [ ] **Step 9:** Commit `feat: katalog pilihan dokumen dan template netral platform`.

### Task 4: Menu pilihan di Discord

**Files:**
- Modify: `src/services/discord.rs` (select menu)
- Modify: `src/services/bot_handler.rs` (`build_start_prompt` sekitar 710, `handle_component` sekitar 405, `!start` sekitar 565, `build_status_prompt`)
- Test: `tests/e2e_bot_flow.rs`

**Interfaces:**
- Consumes: `catalog::list_choices`, `catalog::parse_choice_id`, `catalog::start_session`.
- Produces:
  - `pub struct SelectDef { pub custom_id: String, pub placeholder: String, pub options: Vec<(String, String)> }`
    (label, value).
  - `pub fn msg_response_select(content: &str, select: &SelectDef, ephemeral: bool) -> Value`.
  - `DiscordClient::send_channel_select(&self, channel_id: &str, content: &str, select: &SelectDef) -> Result<()>`.
  - Komponen JSON: `{type:1, components:[{type:3, custom_id, placeholder, options:[{label, value}]}]}`.

- [ ] **Step 1:** Tulis e2e `start_shows_select_with_v1_and_v2`.
  - Interaksi slash `/start` bertanda tangan (pola `post_signed_interaction`).
  - Respons punya komponen `type 3`, `custom_id "pilih_dokumen"`, dan 2 opsi dengan `value`
    berawalan `pilih:`.
- [ ] **Step 2:** Tulis e2e `selecting_option_starts_session_with_template`.
  - Interaksi komponen `type 3` dengan `data.custom_id = "pilih_dokumen"` dan
    `data.values = ["pilih:<v2>:<tpl>"]`.
  - Respons berisi prompt langkah pertama, dan baris `doc_sessions` terbaru punya
    `template_id` tersebut.
- [ ] **Step 3:** Tulis e2e `legacy_start_doc_button_still_works`.
  - `start_doc:d2p` memulai sesi.
  - Setelah v1 dinonaktifkan, balasannya "Tipe dokumen tidak ditemukan atau nonaktif.".
- [ ] **Step 4:** Tulis e2e `status_mentions_version_and_template`. `/status` setelah memilih v2
  berisi `v2` dan `Nama + tanggal`.
- [ ] **Step 5:** Jalankan test. Hasil yang benar: FAIL.
- [ ] **Step 6:** Implementasi.
  - `!start` di Gateway memakai `send_channel_select`.
  - Pilihan yang sudah tidak tersedia dibalas "Pilihan ini sudah tidak aktif. Jalankan /start
    lagi.".
- [ ] **Step 7:** Jalankan `cargo test`. Hasil yang benar: PASS.
- [ ] **Step 8:** Commit `feat: menu pilihan versi dan template di /start`.

### Task 5: Admin — versi, template berlabel, pola nama file

**Files:**
- Modify: `src/http/handlers/admin.rs` (`doc_types_index`, `doc_types_edit`, `templates_upload`,
  `templates_save_typst`, `templates_activate`, dan handler baru)
- Modify: `src/routes/web.rs`
- Modify: `resources/views/admin/doc_types.html`, `resources/views/admin/doc_type_edit.html`
- Test: `tests/e2e_bot_flow.rs`

**Interfaces:**
- Consumes: `save_new_template` (Task 2), `wib_timestamp` dan `FilenameVars` (Task 1).
- Produces route baru:
  - `POST /admin/doc-types/{id}/new-version`: salin versi, redirect ke versi baru.
  - `POST /admin/templates/{id}/toggle`: aktif/nonaktif satu template tanpa menyentuh template
    lain. Menggantikan perilaku eksklusif `templates_activate`, dengan route lama tetap
    diarahkan ke perilaku toggle.
  - `POST /admin/templates/{id}/label`: ubah label.
  - `POST /admin/doc-types/{id}/filename`: simpan `filename_template` ke `schema_json`.
- Form fields:
  - upload: `label` (opsional);
  - editor Typst: `template_id` (template yang diedit) dan `label`;
  - pola nama file: `filename_template`.

- [ ] **Step 1:** Tulis e2e `new_version_clones_inactive_with_templates`.
  - POST new-version untuk v2 → ada family `d2p` versi 3, slug `d2p-v3`, `is_active = false`,
    dan template "Nama + tanggal" tersalin dalam keadaan aktif.
  - POST kedua → versi 4.
- [ ] **Step 2:** Tulis e2e `template_toggle_is_independent`. Dua template aktif di v1; toggle
  satu, yang lain tetap aktif.
- [ ] **Step 3:** Tulis e2e `filename_pattern_saved_and_previewed`.
  - POST pola `{slug}-{pembuat}-{tanggal}` → `schema_json` berisi pola itu.
  - `GET` halaman edit menampilkan contoh nama file berawalan `d2p-` dan berakhiran `.pdf`.
- [ ] **Step 4:** Tulis e2e `doc_types_index_groups_versions`. Halaman daftar memuat "v1",
  "v2", dan tombol "Buat versi baru".
- [ ] **Step 5:** Jalankan test. Hasil yang benar: FAIL.
- [ ] **Step 6:** Implementasi handler dan view dalam gaya admin sekarang.
  - Contoh nama file dihitung server dengan `wib_timestamp(Utc::now())`, `pembuat = "Nama Pembuat"`,
    `username = "username"`, dan label template aktif pertama.
  - Tampilkan daftar placeholder di bawah input.
  - Bentrok unik saat membuat versi menghasilkan flash error, bukan 500.
- [ ] **Step 7:** Jalankan `cargo test`. Hasil yang benar: PASS.
- [ ] **Step 8:** Commit `feat: kelola versi, label template, dan pola nama file di admin`.

### Verifikasi akhir

- [ ] `cargo test` hijau di working tree bersih.
- [ ] Jalankan lokal dengan SQLite sementara (Gateway mati, token palsu):
  - `/admin/doc-types` menampilkan D2P v1 dan v2;
  - "Buat versi baru" bekerja;
  - contoh nama file tampil dalam WIB.
- [ ] Migrasi diuji pada salinan skema mirip produksi: database berisi v1 lama tanpa kolom baru,
  lalu `migrate --force` → v2 terbentuk, label diisi seeder, dan sesi lama tetap bisa
  generate.
