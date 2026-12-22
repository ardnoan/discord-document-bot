# Universal Discord Document Automation Bot (Laravel Rust)

Bot Discord dan Telegram serbaguna untuk mengumpulkan foto/evidence dan membuat dokumen otomatis (**PDF via Typst** maupun **Word `.docx`**) dengan arsitektur **zero-hardcode** dan optimasi **free hosting** (single native binary, hemat RAM, tanpa LibreOffice/Chromium).

Dokumen bawaan pertama (via seeder): **D2P (Document to Production)**.

## Dua Mode Discord (Bebas Pilih Sesuai Hosting)

1. **HTTP Interactions Endpoint (`POST /webhook/discord`) — Cocok untuk Free Hosting (Render / Koyeb):**
   - Berjalan di **1 port HTTP** yang sama dengan Web Admin (`/admin`), sudah diverifikasi **Ed25519 signature** wajib dari Discord.
   - Mendukung slash command (`/start`, `/upload` 1–5 foto sekaligus, `/status`, `/create_doc`, `/cancel`, `/language`, `/help`), **tombol interaktif**, dan **Modal Form** untuk input metadata mode `guided`.
2. **Gateway WebSocket (`bot:gateway`) — Cocok untuk Lokal / VPS:**
   - Tanpa perlu ngrok/public URL! User bisa langsung **drag & drop banyak foto (hingga 10 per pesan)** ke DM atau channel, mengetik jawaban metadata langsung di chat, atau memakai `!start`, `!status`, `!create_doc`, `!cancel`.
   - Bisa juga diaktifkan di dalam proses web server dengan `DISCORD_ENABLE_GATEWAY=true`.

## Fitur Utama

- **Universal & Zero-Hardcode:** Tipe dokumen, field metadata, kategori/section foto, dan aturan kompresi disimpan sebagai YAML/JSON di database — bisa ditambah atau diubah tanpa menyentuh source code.
- **Dual Output Engine (Pure Rust):**
  - **PDF (`.pdf`)** via `typst` + `typst-pdf` (compile in-memory, font embedded).
  - **Word (`.docx`)** via manipulasi XML ZIP (`zip` + `quick-xml`) dari template Microsoft Word / Google Docs asli.
- **Manajemen No-Code:**
  - **Web Admin Panel (`/admin`)**: Kelola tipe dokumen, editor YAML/JSON schema, upload/download/rollback template, whitelist user Discord dan Telegram, dan riwayat log.
  - **Discord Admin Slash Commands**: `/admin_users`, `/admin_allow`, `/admin_revoke`, `/admin_docs`, `/admin_upload_template`, `/admin_upload_schema`.
- **Hemat Storage & RAM:**
  - Template disimpan di PostgreSQL (`BYTEA`), tahan ephemeral filesystem.
  - Foto draft disimpan sebagai referensi URL lampiran Discord (+ `channel_id`/`message_id`/`attachment_id` agar otomatis me-refresh URL signed jika kedaluwarsa), lalu diunduh & di-resize hanya saat `/create_doc` dijalankan.

## Persiapan Discord Developer Portal

1. Buka [Discord Developer Portal](https://discord.com/developers/applications) → **New Application**.
2. Dari tab **General Information**, salin:
   - `APPLICATION ID` → `DISCORD_APPLICATION_ID`
   - `PUBLIC KEY` → `DISCORD_PUBLIC_KEY`
3. Dari tab **Bot**, klik **Reset Token** → salin ke `DISCORD_BOT_TOKEN`.
   - *(Khusus jika memakai mode `bot:gateway`)*: aktifkan **Message Content Intent** di tab **Bot**.
4. Invite bot ke server Anda (atau aktifkan User Install):
   - Tab **OAuth2** → **URL Generator** → pilih scope `bot` dan `applications.commands` → permission `View Channels`, `Send Messages`, `Attach Files`, `Read Message History`. Tombol **Unduh** di admin membaca lagi pesan dokumen, jadi bot perlu bisa melihat channel tempat dokumen dikirim. Dokumen yang dibuat di DM grup atau server yang tidak punya bot ini (mode User Install) tidak bisa diunduh dari admin.

## Mengaktifkan Telegram (opsional)

Alurnya sama dengan Discord, dengan tipe dokumen, template, whitelist, dan log yang sama. Bot memakai long polling,
jadi tidak perlu HTTPS atau alamat publik.

1. Di Telegram, buka [@BotFather](https://t.me/BotFather) → `/newbot` → ikuti petunjuknya → salin token yang diberikan.
2. Isi token itu ke environment `TELEGRAM_BOT_TOKEN`, lalu jalankan ulang server. Log menampilkan `Telegram bot READY!`.
   Kalau kosong, bagian Telegram tidak berjalan.
3. Setiap user mengirim `/start` ke bot. Yang belum terdaftar mendapat balasan berisi ID Telegram-nya; tambahkan ID itu
   di `/admin` → **Whitelist** dengan platform **Telegram**.

Hal yang berbeda dari Discord:

- Whitelist selalu berlaku di Telegram, juga saat `BOT_OPEN_ACCESS=true`. Akun Discord dan Telegram seseorang didaftarkan terpisah.
- Hanya lewat chat pribadi dengan bot, tidak di grup. Isian dijawab dengan mengetik, dan `/skip` melewati isian opsional.
- Foto yang dikirim biasa dikompres Telegram. Kirim sebagai **File** (JPG/PNG/WEBP, maksimal 20 MB) kalau tulisannya harus tetap tajam.
- Satu token hanya untuk satu server. Jangan menjalankan bot lokal dengan token produksi.

## Pengembangan Lokal (SQLite + Gateway, Tanpa ngrok)

1. Salin `.env.example` menjadi `.env`, isi `DISCORD_BOT_TOKEN`, `DISCORD_APPLICATION_ID`, `DISCORD_PUBLIC_KEY`, `DISCORD_GUILD_ID` (opsional), `BOOTSTRAP_ADMIN_DISCORD_ID`, dan `ADMIN_PASSWORD` (minimal 12 karakter).
2. Generate `APP_KEY`:
   ```powershell
   cargo run -- key:generate --show
   ```
3. Setup SQLite, migration, dan seeder starter D2P:
   ```powershell
   mkdir storage\app
   cargo run -- migrate --force
   cargo run -- bot:seed
   ```
4. Daftarkan slash commands (instan jika `DISCORD_GUILD_ID` diisi):
   ```powershell
   cargo run -- bot:register
   ```
5. Jalankan Web Admin (`http://127.0.0.1:8000/admin`):
   ```powershell
   cargo run
   ```
6. Jalankan bot mode Gateway (di terminal kedua — langsung support drag & drop foto!):
   ```powershell
   cargo run -- bot:gateway
   ```

## Deploy Gratis (Render / Koyeb + Neon / Supabase Postgres)

1. Buat database **PostgreSQL gratis** di [Neon](https://neon.tech) atau [Supabase](https://supabase.com).
2. Push repository ini ke GitHub dan deploy sebagai **Web Service (Docker, Free Plan)** menggunakan [render.yaml](render.yaml) (atau Koyeb).
3. Isi env vars: `APP_KEY`, `APP_URL`, `DB_CONNECTION=postgres`, `DATABASE_URL`, `DISCORD_BOT_TOKEN`, `DISCORD_APPLICATION_ID`, `DISCORD_PUBLIC_KEY`, `BOOTSTRAP_ADMIN_DISCORD_ID`, `ADMIN_PASSWORD` (minimal 12 karakter).
   Isi juga `TRUSTED_PROXIES=*` (sudah ada di render.yaml) agar IP klien di belakang proxy Render/Koyeb terbaca benar.
4. Di **Discord Developer Portal → General Information → Interactions Endpoint URL**, isi:
   ```
   https://NAMA-APP.onrender.com/webhook/discord
   ```
   Discord akan otomatis mengirim ping Ed25519 untuk memverifikasi endpoint.
5. Daftarkan slash command (sekali saja dari laptop atau server):
   ```powershell
   cargo run -- bot:register
   ```
6. Container otomatis menjalankan `migrate --force` dan `bot:seed` saat startup.

## Deploy Gratis di Wispbyte (Gateway + Neon)

Free plan Wispbyte hanya 512 MB RAM / 1 GB disk, jadi **binary di-build oleh GitHub Actions**
([.github/workflows/docbot-release.yml](.github/workflows/docbot-release.yml)) dan server hanya mengunduhnya.
Wispbyte memberi IP:port tanpa HTTPS, jadi bot memakai **mode Gateway** (slash command tetap jalan lewat `INTERACTION_CREATE`).

1. **Pipeline:** push ke `main` (atau jalankan *Actions → docbot-release → Run workflow*).
   Hasilnya release `docbot-latest` berisi `docbot-linux-x86_64.tar.gz` (binary + `resources/views`).
2. **Token GitHub:** tidak perlu. Repo `ardnoan/discord-document-bot` public, jadi server mengunduh release tanpa login.
3. **Neon:** Console → project → *Branches* → pilih branch → **Connect** → matikan *Connection pooling* → salin
   connection string. Pertahankan `sslmode=require`; hapus `&channel_binding=require` kalau koneksi gagal.
4. **Wispbyte → Configuration → Startup:**
   - Docker image: `rust_latest`.
   - *Git Repo Address* dan *Git Branch* **kosongkan**, *Auto Update* mati.
   - *Git Access Token* (`ACCESS_TOKEN`): kosongkan.
   - *Startup Command*: salin baris perintah dari [deploy/wispbyte-startup.sh](deploy/wispbyte-startup.sh).
5. **Wispbyte → Configuration → Environment:** `APP_ENV=production`, `APP_DEBUG=false`, `APP_KEY`, `APP_URL=http://IP:PORT`,
   `SERVER_HOST=0.0.0.0`, `SERVER_PORT` = port di tab *Ports*, `DB_CONNECTION=postgres`, `DATABASE_URL` (Neon),
   `SESSION_DRIVER=database`, `DISCORD_ENABLE_GATEWAY=true`, `DISCORD_BOT_TOKEN`, `DISCORD_APPLICATION_ID`,
   `DISCORD_PUBLIC_KEY`, `BOOTSTRAP_ADMIN_DISCORD_ID`, `ADMIN_PASSWORD` (minimal 12 karakter), `BOT_OPEN_ACCESS=false`.
   Untuk Telegram, tambahkan `TELEGRAM_BOT_TOKEN` (lihat *Mengaktifkan Telegram*).
   `TRUSTED_PROXIES` biarkan kosong: Wispbyte tanpa proxy, jadi header `X-Forwarded-For` tidak dipercaya.
6. **Discord Developer Portal:** aktifkan *Message Content Intent*, dan **kosongkan** *Interactions Endpoint URL*
   (kalau diisi, interaksi tidak dikirim lewat Gateway). Slash command didaftarkan otomatis setiap kali server
   dengan `DISCORD_ENABLE_GATEWAY=true` menyala.
7. **Start** di Console. Log harus menampilkan migrasi, seeder, lalu `starting background Gateway listener`.
   Update berikutnya cukup push ke `main`, tunggu Actions hijau, lalu **Restart** server.

> `/admin` di Wispbyte berjalan lewat HTTP biasa (tanpa TLS): pakai `ADMIN_PASSWORD` yang kuat dan unik.

## Bahasa (English / Indonesia)

Bawaannya bahasa Inggris. Atur `DEFAULT_LANGUAGE=id` di Environment kalau bawaannya mau bahasa Indonesia.

- **Web admin:** tombol **EN / ID** di menu dan di halaman login. Pilihan disimpan di browser itu.
- **Bot:** setiap user memilih sendiri lewat `/language` (di chat Discord bisa juga `!language`). Pilihan disimpan bersama data whitelist-nya.
- Isi dokumen, label isian, dan nama placeholder tidak diterjemahkan; semuanya mengikuti template.

## Nama File Dokumen

Atur di `/admin` → buka tipe dokumen → panel **Nama file**. Contoh hasilnya langsung berubah saat pola diketik; klik placeholder untuk menyisipkannya.

- **Capture D2P (v3)** memakai `Capture D2P {tanggal} {aplikasi}`. Alurnya `/start`, kirim foto, **Create Doc**. Nama aplikasi, module, dan direktori boleh diketik (sebelum atau sesudah foto) atau dilewati: `Capture D2P 22-12-2026 Billing Payment src-payment.pdf` atau `Capture D2P 22-12-2026.pdf`.
- D2P v1 dan v2 memakai `Capture D2P {tanggal}`.
- Spasi dipertahankan kalau polanya memakai spasi. Karakter selain huruf, angka, `-`, dan `_` diganti `-`.
- Kalau hanya ada satu dokumen aktif, `/start` langsung memulainya tanpa menu.

## Custom Template Tanpa Coding

- **Word (`.docx`):** Download `d2p_starter.docx` dari `/admin`, edit di Microsoft Word / Google Docs dengan placeholder `{{doc_name}}`, `{{generated_at}}`, `{{generated_by}}`, `{{project_name}}`, serta loop `{{#photos}} ... {{index}} {{caption}} [1 gambar dummy] {{/photos}}` atau `{{#section:pre_check}} ... {{/section:pre_check}}`. Upload kembali lewat `/admin` atau `/admin_upload_template`.
- **PDF (`.typ` Typst):** Download `d2p_starter.typ` dari `/admin`. Semua data dikirim via `sys.inputs`. Upload kembali lewat `/admin` atau `/admin_upload_template`.
