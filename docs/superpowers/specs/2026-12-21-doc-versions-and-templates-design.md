# Versi dokumen, pilihan template, nama file, dan D2P v2

Tanggal: 2026-12-21 · Status: draf, menunggu builder check dan persetujuan

## Kenapa

Sekarang hanya ada satu tipe dokumen (D2P), dan isinya cuma foto yang ditumpuk. User ingin:

- membuat versi baru dari sebuah dokumen (v1, v2, …) yang bisa diaktifkan atau dinonaktifkan
  satu per satu;
- memilih template saat `/start` di Discord;
- mengatur pola nama file dokumen dari panel admin, tanpa YAML dan tanpa hardcode;
- D2P v2 yang mencantumkan siapa pembuatnya dan tanggal hari itu.

Proyek ini nanti juga harus bisa jalan di Telegram, jadi semua kode baru harus netral platform.

## Tujuan

1. Satu keluarga dokumen (misalnya D2P) bisa punya banyak versi. Setiap versi bisa diaktifkan
   atau dinonaktifkan sendiri, dan admin bisa membuat versi baru dengan sekali klik.
2. Setiap versi bisa punya beberapa template aktif. Setiap template punya nama tampilan yang
   diisi admin.
3. `/start` (dan `!start` di mode Gateway) menampilkan satu menu yang berisi setiap kombinasi
   versi dan template aktif. User memilih sekali, lalu sesi menyimpan pilihan itu.
4. Pola nama file dokumen diatur lewat formulir di admin, memakai placeholder, dengan contoh
   hasil yang terlihat.
5. Semua tanggal dan jam di dokumen dan nama file memakai WIB.
6. D2P v2 tersedia dan aktif: judul, "Dibuat oleh: <nama>", "Tanggal: 21/12/2026 14:19 WIB",
   lalu foto.

## Bukan tujuan

- Tampilan Pixel RPG (pekerjaan 3). Halaman admin yang baru atau berubah memakai gaya admin
  sekarang.
- Formulir isian dokumen tanpa YAML (ikut pekerjaan 3).
- Dukungan Telegram itu sendiri. Pekerjaan ini hanya menyiapkan inti yang netral platform
  (lihat bagian "Persiapan Telegram").
- Menyimpan dokumen hasil generate (pekerjaan 4).

## Anti-tujuan

- Bot yang sedang online tidak boleh rusak. Sesi draft yang sudah berjalan saat deploy harus tetap
  bisa diselesaikan.
- Data dan template yang sudah diubah admin tidak boleh ditimpa oleh seeder.
- Kode inti yang baru tidak boleh bergantung pada modul Discord.

## Batasan

- Database: PostgreSQL (Neon) di produksi, SQLite di test. Migrasi hanya boleh menambah (kolom
  nullable atau ber-default), tidak boleh menghapus atau mengganti nama. Migrasi jalan otomatis
  di startup (`migrate --force`).
- Menu pilihan Discord (string select): maksimal 25 opsi, label maksimal 100 karakter,
  `custom_id` dan `value` maksimal 100 karakter.
- Telegram `callback_data` maksimal 64 byte, jadi ID pilihan harus pendek.
- WIB = UTC+7 tanpa daylight saving; offset tetap sudah cukup.
- Nama file tidak boleh berisi `/` atau `:`. Sanitasi yang ada (`DocSchema::render_filename`)
  mengubah karakter selain huruf, angka, `-`, `_` menjadi `-`.

## Pendekatan

Versi, dipertimbangkan:

- **A. Satu versi = satu baris `doc_types`** plus kolom keluarga dan nomor versi. Sesi, template,
  generator, dan log tidak perlu diubah.
- **B. Tabel `doc_type_versions` terpisah.** Paling rapi, tapi menyentuh hampir semua bagian dan
  butuh migrasi data. Berisiko untuk bot yang sudah online.
- **C. Versi hanya di template** (beberapa template aktif, dipilih saat `/start`). Cepat, tapi
  versi tidak bisa punya isian atau aturan foto sendiri.

**Dipilih user: gabungan A + C.** Versi (A) mengatur isi: isian dan aturan foto. Template (C)
mengatur tampilan. Satu versi bisa punya beberapa template aktif.

Pemilihan di Discord, dipertimbangkan: (1) satu menu gabungan versi × template, atau (2) dua
langkah, versi dulu lalu template. **Dipilih user: (1) satu menu gabungan.**

## Desain

### 1. Data (satu migrasi baru, aditif)

- `doc_types`: tambah `family` (string, nullable) dan `version` (integer, default 1).
  - Isi baris lama: `family = slug`, `version = 1`.
  - Kombinasi `(family, version)` harus unik.
  - `slug` tetap unik dan tetap dipakai di perintah admin yang sudah ada.
- `doc_templates`: tambah `label` (string, nullable). Migrasi membiarkannya NULL; seeder yang
  mengisinya (lihat bagian 6).
  - Aturan aktif berubah: beberapa template boleh aktif sekaligus untuk satu tipe dokumen.
  - Upload template baru tetap membuatnya aktif, tapi hanya menonaktifkan template lama yang
    **labelnya sama** (format sama, tipe dokumen sama).
  - Label template baru *(keputusan builder-check)*:
    - Upload di web dan editor Typst inline punya isian **Label** (opsional).
    - Editor inline selalu mengedit satu template tertentu, dipilih dari daftar. Isian labelnya
      sudah terisi label template itu, jadi menyimpan tanpa mengubah label berarti mengganti
      template itu.
    - Upload web dengan label kosong: label = nama file tanpa ekstensi.
    - `/admin_upload_template` di Discord tidak diberi opsi label, supaya daftar slash command
      tidak berubah. Upload ini mengganti template aktif **terbaru** dengan format yang sama dan
      memakai labelnya. Kalau belum ada template aktif, label = nama file tanpa ekstensi.
    - Template awal yang dibuat saat admin membuat tipe dokumen baru diberi label "Standar".
- Migrasi yang sama juga membuat D2P v2 (bagian 6). Karena migrasi hanya jalan sekali, v2 yang
  dihapus admin tidak akan muncul lagi.
- `doc_sessions`: tambah `template_id` (big integer, nullable).
  - Kosong untuk sesi lama.

### 2. Inti netral platform (kode baru, tanpa import modul Discord)

- **Waktu WIB.** Satu fungsi mengembalikan:
  - teks dokumen: `21/12/2026` dan `14:19`;
  - nama file: `21-12-2026` dan `14-19`.
- **Katalog pilihan.** Daftar `DocChoice { id, label }` untuk semua kombinasi
  (versi aktif × template aktif yang formatnya cocok dengan `output_format` versi itu).
  - Urutan: keluarga, nomor versi, label template.
  - Format label: `<nama keluarga> v<versi> · <label template>`, dipotong di 100 karakter.
  - `id` = `pilih:<doc_type_id>:<template_id>`.
  - Versi tanpa template aktif tidak muncul.
  - Lebih dari 25 kombinasi: ambil 25 pertama dan catat `WARN` di log.
  - Ada fungsi kebalikannya untuk membaca `id`, dan pilihan yang sudah tidak aktif ditolak
    dengan pesan yang jelas.
- **Memulai sesi dari pilihan.** Batalkan draft lama user (perilaku sekarang), lalu simpan
  `doc_type_id` dan `template_id`.
- **Nama file.** Pola disimpan di `filename_template` dalam schema (tempat yang sudah ada).

  | Placeholder | Isi |
  |---|---|
  | `{slug}` | slug versi |
  | `{versi}` | nomor versi |
  | `{template}` | label template |
  | `{tanggal}` | `21-12-2026` |
  | `{jam}` | `14-19` |
  | `{pembuat}` | nama dari whitelist |
  | `{username}` | username platform |

  - Kunci isian dokumen juga bisa dipakai sebagai placeholder.
  - `{date}` (lama) tetap didukung dan berarti `{tanggal}-{jam}`.
  - Default: `{slug}-{tanggal}-{jam}`. Nama file berubah dari `d2p-20261221-0719` (UTC) menjadi
    `d2p-21-12-2026-14-19` (WIB), dan ini disengaja.
- **Input template.** Kunci `generated_at` dan `generated_date` tetap ada, tapi isinya WIB:
  `generated_date = "21/12/2026"`, `generated_at = "21/12/2026 14:19 WIB"`.
  - Ditambah `generated_time = "14:19"`.
  - Berlaku untuk Typst dan DOCX.

### 3. Pembuatan dokumen

- Pakai `template_id` dari sesi kalau template itu masih ada, walaupun sudah dinonaktifkan. Sesi
  terkunci ke pilihannya.
- Kalau `template_id` kosong (sesi lama) atau template-nya sudah dihapus: pakai template aktif
  terbaru seperti sekarang.

### 4. Adaptor Discord

- `/start` dan `!start` mengirim pesan dengan satu string select (`custom_id = "pilih_dokumen"`).
  Opsinya diambil dari katalog.
  - Katalog kosong: pesan "Belum ada dokumen aktif…" seperti sekarang.
- Interaksi select menu (`component_type` 3, `data.values[0]`) membaca `id`, memulai sesi, lalu
  menampilkan langkah pertama seperti sekarang.
  - Berlaku di mode webhook dan Gateway.
- Tombol lama `start_doc:<slug>` di pesan yang sudah terkirim tetap dilayani: pakai template
  aktif terbaru.
- `/status` dan pesan langkah menyebut versi dan template yang dipakai.

### 5. Web admin (gaya sekarang)

- Daftar tipe dokumen dikelompokkan per keluarga, dengan kolom versi, status, jumlah template
  aktif, dan tombol aktif/nonaktif.
- Tombol **Buat versi baru** di setiap versi:
  - salin baris (keluarga sama, versi = maksimum + 1, slug `<family>-v<versi>`, **nonaktif**);
  - salin semua template aktif beserta labelnya.
  - Versi baru nonaktif supaya user tidak melihat versi setengah jadi.
- Halaman edit versi:
  - template bisa diberi label, diaktifkan atau dinonaktifkan satu per satu, dihapus, dan
    diunduh;
  - formulir **Pola nama file** dengan daftar placeholder dan contoh hasil yang dihitung server
    dari data contoh dan waktu sekarang (WIB).
- Membuat tipe dokumen baru tanpa versi: `family = slug`, `version = 1`.

### 6. Data awal

**Seeder (idempoten, jalan tiap startup)** hanya mengisi `label` yang masih NULL:

- Template Typst **aktif terbaru** milik slug `d2p` → "Foto saja (3 per halaman)".
- Template lain → nama file tanpa ekstensi.
- Label yang sudah terisi tidak pernah diubah.
- Database kosong (instal baru): seeder membuat D2P v1 seperti sekarang, ditambah D2P v2 seperti
  di bawah.

**D2P v2 dibuat sekali oleh migrasi baru** *(keputusan builder-check)*. Karena migrasi hanya
jalan sekali, v2 yang dihapus admin tidak kembali.

- Lewati tanpa error kalau slug `d2p-v2` sudah ada, kalau kombinasi (family `d2p`, versi 2)
  sudah ada, atau kalau tabel `doc_types` masih kosong. Database kosong berarti instal baru,
  dan di situ seeder yang membuat v1 dan v2. Kalau migrasi membuat v2 di database kosong,
  seeder (yang hanya jalan saat tabel kosong) tidak akan pernah membuat v1.
- Tetap dibuat walaupun v1 sudah dihapus.
- Isinya:
  - keluarga `d2p`, versi 2, nama "D2P (Document to Production)", **aktif**;
  - `output_format = pdf`, `input_mode = free`;
  - schema dari `resources/templates/d2p_schema.yaml` yang dibundel (bukan dari baris v1 di
    database, supaya v2 tidak ikut berubah format kalau admin pernah mengubah v1).
- Satu template Typst berlabel "Nama + tanggal" berisi judul, "Dibuat oleh: <generated_by>",
  "Tanggal: <generated_date> <generated_time> WIB", lalu foto 3 per halaman.

### 7. Persiapan Telegram (dicatat, tidak dikerjakan)

Masih khusus Discord dan perlu proyek sendiri:

- identitas user (`discord_user_id` → platform + ID);
- penerimaan foto dan pengiriman file;
- perintah bot.

Katalog, waktu WIB, nama file, sesi dari pilihan, dan pembuatan dokumen sudah bisa dipakai
adaptor Telegram.

## Test yang diharapkan

- Unit:
  - format waktu WIB, termasuk lewat tengah malam UTC (17:30 UTC = 00:30 WIB besoknya);
  - placeholder nama file termasuk `{date}` lama dan sanitasi;
  - label katalog dipotong 100 karakter;
  - batas 25 opsi;
  - baca dan tulis `id` pilihan.
- e2e:
  - menu `/start` berisi v1 dan v2;
  - memilih opsi memulai sesi dengan `template_id`;
  - pembuatan dokumen memakai template pilihan walaupun template itu kemudian dinonaktifkan;
  - sesi lama tanpa `template_id` tetap jadi dokumen;
  - tombol lama `start_doc:d2p` tetap bekerja;
  - "Buat versi baru" menghasilkan versi nonaktif dengan template tersalin;
  - seeder dua kali tidak menduplikasi v2 dan tidak menimpa label yang diubah admin.

## Dampak deploy

Migrasi aditif jalan otomatis saat restart di Wispbyte. Sesi draft lama tetap bisa diselesaikan.
User langsung melihat D2P v1 dan v2 di menu `/start`. Daftar slash command tidak berubah, jadi
`bot:register` tidak perlu dijalankan ulang.

## Diserahkan ke builder

Letak modul inti, nama fungsi dan struct, cara menghitung contoh nama file (di server, boleh
ditambah pratinjau JS), dan isi persis template Typst v2 di luar baris yang ditetapkan di atas.
