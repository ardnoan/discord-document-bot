# Pengamanan Login Web Admin — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Login `/admin` tidak bisa dipakai dengan password lemah, tebakan dibatasi 5 kali gagal per 15 menit per IP, dan IP klien tidak bisa dipalsukan lewat `X-Forwarded-For`.

**Architecture:** Aturan password ada di `src/config/services.rs` sebagai fungsi murni. Pembatasan memakai `laravel::rate_limit` (store cache default `memory`) di `login_submit`. Proxy tepercaya dibaca dari env `TRUSTED_PROXIES` di `with_middleware`, menggantikan `trust_proxies(["*"])`.

**Tech Stack:** Rust 2024, laravel-rust 0.4 (`rate_limit`, `try_trust_proxies`, `#[laravel::test]`), minijinja.

**Spec:** `docs/superpowers/specs/2026-12-21-admin-login-hardening-design.md`

## Global Constraints

- Bot Discord tidak boleh berhenti karena password admin lemah; hanya login `/admin` yang dikunci.
- Password tidak aman: kosong (setelah trim), `admin123`, `change-me-strong-password`, atau kurang dari 12 karakter.
- Batas: 5 percobaan gagal per 15 menit per IP klien; selama terkunci password tidak diperiksa; login berhasil menghapus hitungan.
- `TRUSTED_PROXIES` default kosong = tidak memercayai proxy; nilai tidak valid → `WARN` dan tetap tidak memercayai proxy.
- Teks pesan bahasa Indonesia, kalimat biasa:
  - `ADMIN_PASSWORD belum aman, login /admin dikunci. Atur ADMIN_PASSWORD minimal 12 karakter di Environment.`
  - `Terlalu banyak percobaan login. Coba lagi dalam {N} menit.` (N dibulatkan ke atas, minimal 1)
  - `Password admin salah.` (tetap seperti sekarang)

## Review Focus

- Password dengan spasi di depan/belakang (`"  admin123  "`) harus dianggap `admin123` → tidak aman. Test di Task 1.
- Penyerang mengirim `X-Forwarded-For` berganti-ganti → tetap terkunci karena proxy tidak dipercaya. Test di Task 2.
- Password benar dikirim saat terkunci → tetap ditolak dengan pesan batas, bukan login. Test di Task 2.
- `TRUSTED_PROXIES=" 10.0.0.0/8 , ,*"` (spasi, entri kosong) → entri kosong dibuang. Test di Task 3.
- Hitungan gagal untuk satu IP tidak ikut terhapus oleh login berhasil dari IP lain: perilaku bawaan karena key per IP; tidak perlu test tambahan.

---

### Task 1: Aturan password lemah mengunci login

**Files:**
- Modify: `src/config/services.rs` (default `ADMIN_PASSWORD` → `""`, tambah fungsi)
- Modify: `src/http/handlers/admin.rs:231-251` (`login_form`, `login_submit`)
- Modify: `src/app.rs` (peringatan saat boot proses `serve`)
- Modify: `resources/views/admin/login.html` (tampilkan pesan kunci, sembunyikan form)
- Test: unit test di `src/config/services.rs`; e2e di `tests/e2e_bot_flow.rs`

**Interfaces:**
- Produces: `pub fn admin_password_is_weak(password: &str) -> bool` di `src/config/services.rs`; `pub const WEAK_ADMIN_PASSWORD_MESSAGE: &str` (teks pertama di Global Constraints).

- [ ] **Step 1: Tulis unit test yang gagal** — `weak_admin_passwords_are_rejected`:
  `assert!` lemah untuk `""`, `"   "`, `"admin123"`, `"  admin123  "`, `"change-me-strong-password"`, `"short-pw-11"` (11 karakter); `assert!(!...)` untuk `"test-admin-pw"` (13) dan `"abcdefghijkl"` (12).
- [ ] **Step 2: Jalankan** `cargo test --lib weak_admin_passwords_are_rejected` → FAIL (fungsi belum ada).
- [ ] **Step 3: Implementasi** `admin_password_is_weak` (trim dulu, lalu cek daftar dan panjang dalam karakter `chars().count()`), ubah default env jadi `""`.
- [ ] **Step 4: Jalankan** test yang sama → PASS.
- [ ] **Step 5: Tulis e2e yang gagal** — `weak_admin_password_locks_login`: buat app dengan `ADMIN_PASSWORD=admin123` (override env di atas `app::testing::configure()`), `GET /admin/login` berisi `WEAK_ADMIN_PASSWORD_MESSAGE`; `POST /admin/login` dengan `password=admin123` redirect ke `/admin/login` dan `GET /admin` tetap redirect ke login.
- [ ] **Step 6: Implementasi**: `login_submit` cek `admin_password_is_weak` sebelum apa pun dan flash pesan itu; `login_form` kirim `locked: bool` ke view, dan view menampilkan pesan tanpa form saat `locked`; di `app.rs` blok yang sama dengan `is_serve_process()` log `tracing::warn!` dengan pesan itu.
- [ ] **Step 7: Jalankan** `cargo test` → semua PASS (test admin lama memakai `test-admin-pw`, tetap lolos).
- [ ] **Step 8: Commit** `fix: kunci login admin kalau ADMIN_PASSWORD lemah` (pathspec file di atas).

### Task 2: Batas percobaan login per IP

**Files:**
- Modify: `src/http/handlers/admin.rs` (`login_submit`)
- Test: `tests/e2e_bot_flow.rs`

**Interfaces:**
- Consumes: `admin_password_is_weak` (Task 1).
- Produces: `const LOGIN_LIMIT: Limit = Limit::per(5, 15.minutes())` (atau setara `per` dengan span 15 menit), key `format!("admin-login:{}", request.ip())`.

- [ ] **Step 1: Tulis e2e yang gagal** — `admin_login_is_throttled_per_ip`:
  5× `POST /admin/login` `password=wrong` → redirect ke login dan flash `Password admin salah.`;
  percobaan ke-6 dengan `password=test-admin-pw` → redirect ke `/admin/login`, flash diawali `Terlalu banyak percobaan login.`;
  percobaan ke-7 dengan header `X-Forwarded-For: 1.2.3.4` dan password benar → tetap terkunci.
- [ ] **Step 2: Tulis e2e** `successful_login_clears_attempts`: 4× salah, 1× benar (login sukses, redirect `/admin`), lalu 5× salah lagi masih mendapat `Password admin salah.` (bukan pesan batas).
- [ ] **Step 3: Jalankan** kedua test → FAIL.
- [ ] **Step 4: Implementasi** di `login_submit` setelah cek password lemah: `rate_limit::check(key, LOGIN_LIMIT)`; kalau `TooManyAttempts` → flash pesan batas dengan `N = ceil(retry_after detik / 60)`, minimal 1, tanpa memeriksa password; password salah → `rate_limit::hit`; password benar → `rate_limit::clear` lalu login seperti sekarang.
- [ ] **Step 5: Jalankan** `cargo test` → PASS. Kalau Step 1 bagian `X-Forwarded-For` gagal, Task 3 belum mengganti `trust_proxies(["*"])`: kerjakan Task 3 Step 3 lebih dulu, lalu kembali ke sini.
- [ ] **Step 6: Commit** `fix: batasi percobaan login admin per IP`.

### Task 3: `TRUSTED_PROXIES` dari env

**Files:**
- Modify: `src/config/services.rs` (field env baru + parser)
- Modify: `src/app.rs:13-16` (`with_middleware`)
- Modify: `render.yaml` (`TRUSTED_PROXIES: "*"`), `.env.example` (baris `TRUSTED_PROXIES=` dengan komentar), `README.md` (bagian Render & Wispbyte, satu baris masing-masing)
- Test: unit test di `src/config/services.rs`

**Interfaces:**
- Produces: `pub fn parse_trusted_proxies(raw: &str) -> Vec<String>`; field `trusted_proxies: String` (`#[env("TRUSTED_PROXIES", default = "")]`) di section yang terbaca di `with_middleware` (pakai `BotSettings` atau section baru `HttpSettings`, pilih yang bisa diakses dari closure `with_middleware(|middleware, config| ...)`).

- [ ] **Step 1: Tulis unit test yang gagal** — `trusted_proxies_are_parsed`: `""` → `[]`; `" 10.0.0.0/8 , ,*"` → `["10.0.0.0/8", "*"]`.
- [ ] **Step 2: Jalankan** → FAIL.
- [ ] **Step 3: Implementasi** parser; di `with_middleware` ganti `trust_proxies(["*"])` dengan: kalau daftar kosong jangan panggil apa pun; kalau tidak, `try_trust_proxies(list)` dan `tracing::warn!` bila error.
- [ ] **Step 4: Jalankan** `cargo test` → semua PASS, termasuk bagian `X-Forwarded-For` di Task 2.
- [ ] **Step 5: Update** `render.yaml`, `.env.example`, README.
- [ ] **Step 6: Commit** `fix: baca proxy tepercaya dari TRUSTED_PROXIES`.

### Verifikasi akhir

- [ ] `cargo test` → semua PASS.
- [ ] Jalankan lokal dengan `ADMIN_PASSWORD=admin123 SERVER_PORT=18766` (token Discord palsu, Gateway mati): halaman `/admin/login` menampilkan pesan kunci, Console menampilkan `WARN`.
- [ ] Jalankan lokal dengan password valid: 6 kali salah lewat `curl` → pesan batas muncul.
