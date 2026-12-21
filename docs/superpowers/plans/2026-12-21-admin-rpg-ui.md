# Tampilan Pixel RPG, Editor Isian, dan Preview — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Semua halaman admin bergaya Pixel RPG; isian, bagian foto, dan aturan gambar diedit
lewat formulir baris; tombol Preview menghasilkan PDF/DOCX contoh dari keadaan yang sedang
diedit.

**Architecture:**
- CSS ditulis di `<style>` pada `resources/views/layouts/admin.html` sebagai satu sistem komponen
  (`.box .btn .tag .dialog .bar`, tabel, input).
  - Tidak ada file statis: release hanya membawa `resources/views`, dan Wispbyte tidak perlu
    diubah.
  - Halaman login berdiri sendiri, jadi blok gaya yang sama disalin ke sana atau dipindah ke
    partial `{% include %}`.
- JS tanpa library, inline di halaman yang membutuhkannya, lewat `{% block scripts %}` baru di
  layout.
- Preview berupa route admin baru yang memakai `render_typst_pdf` / `render_docx` yang sudah
  ada, dengan konteks contoh dan foto JPEG buatan di memori.

**Tech Stack:** Rust, laravel-rust 0.4 (minijinja, autoescape HTML), Typst, crate `image`.

**Spec:** `docs/superpowers/specs/2026-12-21-admin-rpg-ui-design.md`

## Global Constraints

- **Warna:**

  | Peran | Hex |
  |---|---|
  | Latar | `#1d2b53` |
  | Panel | `#000` |
  | Teks / bingkai | `#fff1e8` |
  | Abu | `#c2c3c7` / `#5f574f` |
  | Rust | `#f74c00` |
  | Kuning | `#ffec27` |
  | Hijau | `#00e436` / `#008751` |
  | Biru | `#29adff` |
  | Merah | `#ff004d` |

- **Font:** Press Start 2P (judul panel, tombol, tag; 10–12 px), Pixelify Sans 16–17 px (isi),
  monospace untuk kode. Diambil dari Google Fonts dengan fallback monospace.
- **Aksesibilitas dan tampilan:**
  - fokus keyboard terlihat (outline kuning 3 px);
  - `prefers-reduced-motion` mematikan kedip ▼;
  - layar 375 px tidak boleh scroll horizontal, kecuali tabel di dalam pembungkus
    `overflow-x: auto`.
- **Perilaku tetap:**
  - route, nama field form, dan CSRF tidak berubah;
  - semua test lama lulus. Test yang mencari teks halaman boleh disesuaikan kalau teksnya
    sengaja berubah, dan alasannya disebut di laporan.
- **Balasan JSON:** kalau request ber-header `Accept: application/json`:
  - route update dan create tipe dokumen membalas `422 {"error": "..."}` saat gagal dan
    `200 {"redirect": "..."}` saat berhasil;
  - tanpa header itu, perilakunya redirect + flash seperti sekarang.
- **Preview** (`POST /admin/doc-types/{id}/preview`, di grup `require_admin`, dengan CSRF):
  - Input `schema_text` (opsional), `template_id` (wajib), `template_source` (opsional, khusus
    Typst), `photos` (1–6, default 3).
  - Batas ukuran: `schema_text` dan `template_source` masing-masing maksimal 200 KB.
  - Data contoh:
    - pembuat "Nama Pembuat", username "username", role "admin", waktu WIB sekarang;
    - setiap isian berisi `Contoh <label>`;
    - foto JPEG abu-abu 800×500 bernomor, dibagi ke bagian foto sesuai `min_photos`, sisanya ke
      bagian pertama.
  - Kunci global "satu preview": kalau sedang terpakai → 429 "Preview lain sedang dibuat, coba lagi
    sebentar". Kunci baru dilepas setelah render selesai.
  - Browser menunggu paling lama 20 detik, lalu 504 "Preview terlalu lama".
  - Error template → 422 berisi pesan.
  - Hasil:
    - PDF → `200 application/pdf` inline, header `X-Doc-Filename` berisi nama file hasil
      `render_filename`;
    - DOCX → lampiran.
  - Tidak menulis tabel apa pun.
- **YAML yang ditampilkan** tidak memuat `filename_template`. Simpan tanpa kunci itu
  mempertahankan pola tersimpan; kalau kunci itu ada, nilainya dipakai dan divalidasi seperti
  sekarang.
- Semua teks bahasa Indonesia, kalimat biasa, dan nama aksi konsisten ("Simpan isian" →
  "Isian tersimpan").

## Review Focus

- Isi formulir tidak hilang saat simpan gagal: JS menampilkan error 422 di `.dialog`, dan baris
  tetap ada. Test di Task 3, sisi server.
- Dua preview berbarengan: yang kedua 429, dan kunci terlepas setelah yang pertama selesai,
  termasuk kalau render gagal. Test di Task 4.
- Typst rusak di editor inline → pesan error Typst tampil, tidak 500. Test di Task 4.
- Ganti format output ke format tanpa template aktif yang cocok → flash peringatan /start.
  Test di Task 3.
- Halaman edit untuk versi dengan nol template, label NULL, atau family NULL tetap ter-render.
  Test di Task 2.

---

### Task 1: Sistem visual + halaman umum (layout, login, dashboard, whitelist, log)

**Files:**
- Modify: `resources/views/layouts/admin.html`, `resources/views/admin/login.html`,
  `resources/views/admin/dashboard.html`, `resources/views/admin/users.html`,
  `resources/views/admin/logs.html`
- Test: `tests/e2e_bot_flow.rs` (sesuaikan assert teks bila perlu)

**Interfaces:**
- Produces:
  - kelas CSS `.box`, `.box h2` (judul panel kuning), `.btn`, `.btn.secondary`,
    `.btn.danger`, `.tag`, `.tag.on`, `.tag.off`, `.tag.admin`, `.dialog`, `.dialog.ok`,
    `.dialog.err`, `.dialog.warn`, `.bar > i`, `.table-wrap`, `.grid-2`;
  - `{% block scripts %}` di layout;
  - flash `flash_ok`/`flash_error`/`flash_warn` dirender sebagai `.dialog` oleh layout.

- [ ] **Step 1:** Ganti seluruh CSS layout dengan sistem visual di atas.
  - Header: kepiting SVG pixel (pola 11×7 seperti di `.superpowers/retro-options.html` opsi A,
    warna rust), "DOCBOT", menu Dashboard/Tipe dokumen/Whitelist/Log/Keluar (Keluar tetap form
    POST + CSRF).
  - Menu aktif ditandai ▶.
- [ ] **Step 2:** Login: `.box` di tengah seperti layar judul game, dengan pesan kunci password
  dan batas login sebagai `.dialog`.
- [ ] **Step 3:** Dashboard: angka dalam `.box` kecil, tingkat sukses sebagai `.bar`, porsi
  waktu sebagai bar bertumpuk, dan log terbaru dalam `.table-wrap`.
- [ ] **Step 4:** Whitelist dan Log memakai komponen yang sama; status dan role sebagai `.tag`.
- [ ] **Step 5:** Jalankan `cargo test`. Hasil yang benar: PASS (sesuaikan assert teks yang sengaja
  berubah).
- [ ] **Step 6:** Ambil screenshot halaman lokal (SQLite sementara, Gateway mati, token palsu,
  `ADMIN_PASSWORD` uji) di lebar 1280 dan 375. Simpan di
  `.superpowers/screens/task1-*.png` (folder ini di-ignore).
- [ ] **Step 7:** Commit `feat: sistem visual Pixel RPG untuk layout dan halaman umum admin`.

### Task 2: Halaman tipe dokumen (daftar, buat, edit) bergaya RPG

**Files:**
- Modify: `resources/views/admin/doc_types.html`, `resources/views/admin/doc_type_new.html`,
  `resources/views/admin/doc_type_edit.html`, `src/http/handlers/admin.rs` (YAML tanpa
  `filename_template` saat render)
- Test: `tests/e2e_bot_flow.rs`

**Interfaces:**
- Consumes: kelas CSS dari Task 1.
- Produces:
  - panel edit berurutan: info versi, template, editor Typst, *slot* isian (`#fields-editor`,
    diisi Task 3), pola nama file, *slot* preview (`#preview-panel`, diisi Task 4),
    `<details>` Mode lanjutan YAML;
  - daftar: tombol "Preview" per versi yang menuju `/admin/doc-types/{id}#preview-panel`.

- [ ] **Step 1:** Tulis e2e `edit_yaml_hides_filename_template`. `GET` halaman edit v1 tidak memuat
  `filename_template` di textarea YAML, dan pola nama file tetap tampil di panelnya sendiri.
- [ ] **Step 2:** Tulis e2e `edit_page_renders_edge_versions`. Versi dengan nol template, label NULL,
  dan family NULL → 200.
- [ ] **Step 3:** Jalankan test. Hasil yang benar: FAIL (`filename_template` masih ada di YAML).
- [ ] **Step 4:** Implementasi: restyle tiga halaman, hilangkan `filename_template` dari YAML yang
  dirender, tambahkan tombol Preview di setiap baris daftar.
- [ ] **Step 5:** Jalankan `cargo test`. Hasil yang benar: PASS.
- [ ] **Step 6:** Screenshot daftar dan edit di lebar 1280 dan 375.
- [ ] **Step 7:** Commit `feat: halaman tipe dokumen bergaya Pixel RPG`.

### Task 3: Editor isian tanpa YAML + balasan JSON + peringatan format

**Files:**
- Modify: `resources/views/admin/doc_type_edit.html`, `resources/views/admin/doc_type_new.html`
  (editor baris + JS), `src/http/handlers/admin.rs` (`doc_types_update`, `doc_types_store`:
  balasan JSON; peringatan format; data label upload per format)
- Test: `tests/e2e_bot_flow.rs`

**Interfaces:**
- Produces:
  - JS menyusun schema JSON dari baris (`fields[]`: key, label, required, placeholder;
    `photo_sections[]`: key, label, min_photos, description; `image_rules`) dan mengirim
    `schema_text` lewat `fetch` dengan `Accept: application/json`;
  - helper server `wants_json(&Request) -> bool`;
  - atribut `data-upload-labels='{"typst": "...", "docx": "..."}'` pada form upload.

- [ ] **Step 1:** Tulis e2e `json_update_returns_422_with_message`. Update dengan header JSON dan
  kunci isian `tanggal` → 422, `error` berisi `tanggal_kerja`, dan schema tersimpan tidak
  berubah.
- [ ] **Step 2:** Tulis e2e `json_update_saves_fields_and_sections`. Update dengan header JSON dan
  schema berisi 2 isian + 1 bagian foto → 200 `redirect`; schema tersimpan memuatnya dan
  `filename_template` tidak berubah.
- [ ] **Step 3:** Tulis e2e `json_create_returns_redirect` dan
  `form_update_without_json_still_redirects`.
- [ ] **Step 4:** Tulis e2e `changing_format_without_matching_template_warns`. v2 (hanya Typst)
  diubah ke `docx` → flash berisi teks peringatan /start yang sama dengan toggle template.
- [ ] **Step 5:** Jalankan test. Hasil yang benar: FAIL.
- [ ] **Step 6:** Implementasi.
  - Editor baris dengan "+ Tambah isian" / "+ Tambah bagian foto", ✕, dan ▲▼.
  - Saat halaman dimuat, editor diisi dari schema tersimpan (JSON di
    `<script type="application/json">`, di-escape aman).
  - Error tampil di `.dialog.err` di atas editor tanpa reload.
  - Berhasil → `location = redirect`.
  - Upload: saat file dipilih, label diisi dari `data-upload-labels` sesuai ekstensi, atau
    dikosongkan kalau tidak ada.
- [ ] **Step 7:** Jalankan `cargo test`. Hasil yang benar: PASS. Uji manual di browser lokal:
  tambah, urutkan, hapus baris, simpan, lalu error kunci bawaan tampil tanpa kehilangan baris.
  Ambil screenshot.
- [ ] **Step 8:** Commit `feat: editor isian dan bagian foto tanpa YAML`.

### Task 4: Preview dokumen

**Files:**
- Create: `src/services/preview.rs` (+ `pub mod preview;`)
- Modify: `src/http/handlers/admin.rs`, `src/routes/web.rs`,
  `resources/views/admin/doc_type_edit.html` (panel preview + tombol Preview di editor Typst)
- Test: unit di `preview.rs`, e2e di `tests/e2e_bot_flow.rs`

**Interfaces:**
- Produces:
  - `pub fn sample_photos(count: usize, schema: &DocSchema) -> Vec<RenderPhoto/…>`
    (tipe yang dipakai `DocumentRenderContext`);
  - `pub fn sample_context(doc_type, schema, template_label, photos) -> DocumentRenderContext`;
  - `pub enum PreviewError { Busy, Timeout, Template(String), Invalid(String) }`;
  - `pub async fn render_preview(...) -> Result<(Vec<u8>, String /*filename*/, OutputFormat), PreviewError>`;
  - kunci global berupa `static PREVIEW_LOCK: tokio::sync::Semaphore` (1 permit), dengan permit
    dipindahkan ke dalam closure `spawn_blocking`.

- [ ] **Step 1:** Tulis unit test `sample_photos_follow_min_photos`. Schema dengan bagian A
  (min 2) dan B (min 1), 4 foto → A 3, B 1. Ukuran JPEG 800×500.
- [ ] **Step 2:** Tulis e2e `preview_returns_pdf_from_stored_schema`. Respons `application/pdf`,
  body diawali `%PDF`, header `X-Doc-Filename` diakhiri `.pdf`, dan jumlah `generation_logs`
  tidak berubah.
- [ ] **Step 3:** Tulis e2e `preview_uses_unsaved_schema_and_source`. `schema_text` dengan isian
  `project_name` + `template_source` yang mencetak `inputs.fields.project_name` → PDF berhasil.
  Source rusak → 422 berisi pesan.
- [ ] **Step 4:** Tulis e2e `preview_docx_is_attachment` (versi docx) dan
  `preview_rejects_when_busy` (ambil permit lewat helper test, lalu → 429; setelah dilepas → 200).
- [ ] **Step 5:** Jalankan test. Hasil yang benar: FAIL.
- [ ] **Step 6:** Implementasi route, service, dan UI.
  - JS mengirim form dengan `fetch`.
  - PDF → blob URL di `<iframe>` dan nama file ditampilkan.
  - DOCX → unduh.
  - Error → `.dialog.err`.
  - Tombol Preview di editor Typst mengirim source yang sedang diketik.
- [ ] **Step 7:** Jalankan `cargo test`. Hasil yang benar: PASS. Uji di browser lokal dan ambil
  screenshot PDF tampil di panel.
- [ ] **Step 8:** Commit `feat: preview dokumen dari admin`.

### Task 5: Pemeriksaan visual menyeluruh

- [ ] Jalankan lokal (SQLite sementara) dan ambil screenshot semua halaman di lebar 1280 dan 375.
- [ ] Periksa kontras teks, fokus keyboard (Tab), tidak ada scroll horizontal liar, dan kedip mati
  dengan reduced motion.
- [ ] Perbaiki temuan, jalankan `cargo test`, lalu commit `fix: rapikan tampilan RPG di layar kecil`
  (kalau ada perubahan).
