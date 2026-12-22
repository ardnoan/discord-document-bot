# Tampilan Pixel RPG, editor isian tanpa YAML, dan preview dokumen

Tanggal: 2026-12-21 · Status: disetujui user

## Kenapa

Web admin sekarang bergaya dashboard SaaS umum (Inter, ungu, kartu membulat). User ingin
tampilan **retro 2D**: Rust adalah bahasa "lama tapi masih dipakai", jadi admin-nya harus terasa
seperti game RPG 8-bit. Dari tiga contoh di `.superpowers/retro-options.html`, user memilih
**A (Pixel RPG)**.

Selain tampilan, user meminta dua hal lagi:

- **CRUD di web.** Isian dokumen, bagian foto, dan aturan gambar sekarang hanya bisa diubah
  lewat YAML.
- **Preview dokumen hasil**, supaya admin tidak perlu membuat dokumen sungguhan lewat Discord
  hanya untuk melihat hasilnya.

## Tujuan

1. Semua halaman admin (login, dashboard, tipe dokumen, buat tipe, edit tipe, whitelist, log)
   memakai gaya Pixel RPG yang konsisten.
2. Isian, bagian foto, dan aturan gambar bisa diatur lewat formulir dengan baris yang bisa
   ditambah, dihapus, dan diurutkan. YAML tetap ada sebagai "Mode lanjutan".
3. Tombol **Preview** menghasilkan dokumen contoh dari keadaan formulir yang sedang diedit
   (belum disimpan pun boleh) dan template yang dipilih. PDF tampil di halaman; DOCX diunduh.
4. Tiga sisa kecil dari pekerjaan 2 beres (lihat bagian 6).

## Bukan tujuan

- Mengubah perilaku bot Discord, route, atau aturan validasi yang sudah ada.
- Login admin per user, HTTPS, atau 2FA.
- Preview alur percakapan bot. User memilih preview dokumen saja.
- Font disimpan di dalam proyek. Font diambil dari Google Fonts dan jatuh ke monospace kalau
  tidak tersedia.

## Anti-tujuan

- Tampilan cantik tapi susah dipakai. Tabel dan formulir tetap harus mudah dibaca: font pixel
  hanya untuk judul dan tombol, isi memakai font yang lebih mudah dibaca.
- Preview yang bisa membuat server Wispbyte (512 MB RAM) kehabisan memori atau macet.
- Test lama gagal karena teks halaman berubah tanpa alasan. Teks yang diuji boleh diubah hanya
  kalau memang perlu, dan test-nya disesuaikan di commit yang sama.

## Batasan

- View adalah template minijinja dengan autoescape HTML (laravel-rust 0.4). Semua form POST
  wajib `{{ csrf_field() }}`.
- Tidak ada build tool frontend. CSS dan JS ditulis langsung di template (layout) atau sebagai
  file statis kalau framework menyediakannya; JavaScript tanpa library.
- Server Wispbyte: 512 MB RAM, CPU dibagi. Render Typst di server.
- Harus tetap enak dipakai di HP (lebar 375 px).

## Pendekatan

Gaya visual, dari tiga contoh: A Pixel RPG, B DOS/Turbo Pascal, C handheld 4 warna.
**Dipilih user: A.**

Editor isian, dipertimbangkan:

- **(a) satu formulir dengan baris tambah/hapus/urut, disimpan sekaligus.** Butuh sedikit JS.
- (b) satu formulir kecil per isian. Tanpa JS, tapi banyak simpan dan muat ulang.
- (c) YAML saja, dirapikan.

**Dipilih user: (a)**, plus fitur preview.

Preview, dipertimbangkan:

- **(1) preview dokumen hasil.**
- (2) preview alur bot.

**Dipilih user: (1).**

## Desain

### 1. Sistem visual

**Warna** (palet PICO-8 + oranye Rust):

| Nama | Hex | Dipakai untuk |
|---|---|---|
| malam | `#1d2b53` | latar halaman |
| hitam | `#000000` | panel |
| krem | `#fff1e8` | teks utama, bingkai pixel |
| abu | `#c2c3c7` / `#5f574f` | teks sekunder / garis, status nonaktif |
| rust | `#f74c00` | tombol utama, penanda navigasi aktif |
| kuning | `#ffec27` | judul panel |
| hijau | `#00e436` / `#008751` | status aktif, bar sukses |
| biru | `#29adff` | tombol sekunder, nomor versi |
| merah | `#ff004d` | error, tombol hapus |

**Font:**

- Judul panel, tombol, label status: Press Start 2P, ukuran kecil (10–12 px).
- Isi, tabel, input: VT323 21 px (18 px untuk petunjuk). Pixelify Sans sempat dipakai, tapi angka
  2/5 mirip dan ligatur "fi" membuat "file" terbaca "Ale".
- Kode (YAML, Typst): monospace biasa.

**Komponen:**

- `.box`: panel hitam dengan bingkai pixel krem (box-shadow 4 sisi, sudut bertakik).
- `.btn` (rust), `.btn.secondary` (biru), `.btn.danger` (merah): tombol pixel dengan bayangan
  dalam.
- `.tag`: label status (AKTIF/DRAFT/ADMIN/…).
- `.dialog`: kotak pesan bertanda ▼ berkedip. Dipakai untuk flash sukses, error, dan peringatan,
  dengan warna bingkai sesuai jenisnya.
- `.bar`: bar ala HP untuk persentase (tingkat sukses, porsi waktu render).
- Tabel bergaris putus-putus, input berbingkai pixel, fokus keyboard berupa garis kuning tebal.

**Layout:**

- Header: maskot kepiting pixel (SVG inline, warna rust), judul "DOCBOT", menu atas
  (Dashboard, Tipe dokumen, Whitelist, Log, Keluar). Menu aktif ditandai ▶.
- Di layar sempit, menu turun jadi baris yang bisa di-scroll horizontal.
- Konten maksimal sekitar 1100 px, rata kiri.

**Gerak:** hanya ▼ berkedip di dialog. Dimatikan dengan `prefers-reduced-motion`.

### 2. Halaman

- **Login:** satu `.box` di tengah, mirip layar judul game: kepiting besar, "DOCBOT", input
  password, tombol "Masuk". Pesan kunci password lemah dan pesan batas login tampil sebagai
  `.dialog`.
- **Dashboard:**
  - angka-angka yang sudah ada dalam `.box` kecil;
  - tingkat sukses sebagai `.bar`;
  - rincian waktu (download/proses/render/upload) sebagai bar bertumpuk;
  - log terbaru sebagai tabel.
- **Tipe dokumen:** kelompok per keluarga. Setiap versi satu baris berisi nomor versi (biru),
  slug, format, mode, jumlah template aktif, status `.tag`, tombol aktif/nonaktif, edit, dan
  "Buat versi baru".
- **Buat tipe:** formulir yang sama dengan editor isian (bagian 3) plus slug.
- **Edit tipe**, panel berurutan:
  1. info versi + tombol "Buat versi baru";
  2. template (upload, daftar, label, aktif/nonaktif);
  3. editor Typst inline;
  4. **isian & bagian foto** (bagian 3);
  5. pola nama file;
  6. **preview** (bagian 4);
  7. "Mode lanjutan: YAML/JSON" yang tertutup secara default (`<details>`).
- **Whitelist:** tabel user dengan role `.tag`, form tambah, ubah nama, aktif/nonaktif, hapus.
- **Log:** tabel dengan status `.tag` dan metrik waktu.

### 3. Editor isian tanpa YAML

Satu formulir berisi:

- nama dokumen, format output, mode input, deskripsi;
- **Isian** (daftar baris): kunci, label, wajib (checkbox), placeholder. Tombol "+ Tambah
  isian", ✕ hapus, ▲▼ urutan.
- **Bagian foto** (daftar baris): kunci, label, minimal foto, deskripsi. Tombol yang sama.
- **Aturan gambar:** lebar maksimal (px), kualitas JPEG, maksimal foto per dokumen.

Saat disimpan, JS menyusun semua baris jadi JSON schema dan mengirimnya ke route update yang
sudah ada. Semua validasi server tetap berlaku: kunci valid, kunci bawaan ditolak, aturan
gambar, dan pola nama file. Error tampil sebagai `.dialog`, dan isi formulir **tidak hilang**.
Tanpa JS, "Mode lanjutan" YAML tetap berfungsi.

`filename_template` **tidak ditampilkan** di YAML maupun editor isian; ia diatur di panel pola
nama file. Simpan dari editor atau YAML mempertahankan pola yang tersimpan kalau YAML tidak
menyebutnya. Kalau admin sengaja mengetik `filename_template` di YAML (atau menempel config
lengkap di halaman buat tipe), nilainya tetap dipakai dan divalidasi seperti sekarang. Dengan
begitu test yang ada tetap berlaku *(keputusan builder-check)*. Karena YAML yang ditampilkan
tidak lagi memuat kunci itu, halaman yang basi tidak bisa menimpa pola nama file.

**Error tanpa kehilangan isi formulir** *(keputusan builder-check)*. Kalau JS mengirim formulir
dengan `fetch` dan header `Accept: application/json`, route update dan create yang sudah ada
membalas `422 {"error": "<pesan>"}` saat validasi gagal, dan `{"redirect": "<url>"}` saat
berhasil. Tanpa header itu perilakunya tetap redirect dengan flash seperti sekarang. Ini
menambah jenis balasan, bukan mengubah route.

### 4. Preview dokumen

- **Tombol "Preview" di setiap baris versi pada daftar tipe dokumen** (permintaan user).
  Tombol ini membuka halaman atau panel preview versi itu dengan kontrol yang sama seperti di
  bawah, memakai schema tersimpan.
- Preview di Discord (misalnya tombol "Lihat contoh" di `/start`) dicatat sebagai tambahan
  opsional untuk nanti, bukan bagian pekerjaan ini.
- Panel "Preview" di halaman edit:
  - pilihan template (template aktif dan nonaktif versi ini, yang formatnya cocok);
  - jumlah foto contoh (1–6, default 3);
  - tombol **"Preview"**.
- Editor Typst inline juga punya tombol "Preview" yang memakai source yang sedang diketik,
  belum disimpan.
- Route baru `POST /admin/doc-types/{id}/preview` (di grup `require_admin`, dengan CSRF). Data
  yang dikirim:
  - schema JSON dari keadaan formulir saat ini (opsional, default schema tersimpan);
  - `template_id`;
  - `template_source` (opsional, untuk Typst dari editor);
  - jumlah foto.
- Data contoh:
  - pembuat "Nama Pembuat", username "username", role "admin";
  - waktu WIB sekarang;
  - setiap isian diisi "Contoh <label>";
  - foto contoh berupa JPEG abu-abu 800×500 dengan nomor besar, dibuat di memori, dibagi ke
    bagian foto sesuai `min_photos` lalu sisanya ke bagian pertama.
- Hasil PDF: dikirim inline dan tampil di `<iframe>` di panel itu lewat JS (blob URL). Nama file
  hasil `render_filename` ditampilkan di atas iframe.
- Hasil DOCX: diunduh langsung.
- Error template (misalnya Typst gagal compile): status 422 dengan pesan error Typst yang
  dipotong secukupnya, tampil sebagai `.dialog` merah.
- Batas supaya server aman:
  - hanya **satu preview berjalan sekaligus**. Kalau ada yang sedang jalan, yang lain langsung
    mendapat 429 dengan pesan "Preview lain sedang dibuat, coba lagi sebentar";
  - **batas render bersama**: bot dan preview berbagi 2 slot render (`services::render_limit`).
    Pembuatan dokumen oleh bot menunggu slot kosong; preview langsung mendapat 429 "Server
    sedang membuat dokumen lain, coba lagi sebentar" kalau kedua slot terpakai.
    Bot menunggu slot paling lama 60 detik ("Server sedang sibuk membuat dokumen lain. Coba lagi
    sebentar.") dan menunggu render paling lama 120 detik ("Dokumen terlalu lama disusun. Periksa
    template lewat Preview di admin."); draft lalu kembali bisa dibuat lewat "Coba lagi". Thread
    render bot tidak bisa dibunuh, jadi render yang macet tetap memegang slotnya sampai selesai
    atau server di-restart, dan dicatat sebagai error dengan slug dokumen dan id template;
  - **preview dirender di proses terpisah**: server menjalankan binary yang sama dengan perintah
    tersembunyi `preview:render`. Permintaan (template Typst atau Word dalam base64, schema,
    data versi, jumlah foto, waktu, label template) dikirim sebagai JSON lewat stdin; hasilnya
    (dokumen base64 dan nama file, atau error) ditulis ke stdout setelah penanda khusus.
    Proses anak tidak menyalakan server atau Gateway dan tidak menyentuh database (`booted`
    melewatkan seed untuk perintah ini). Stdin dibatasi 64 MB, stdout yang dibaca
    16 MB (dokumen sampai 12 MB; preview 6 foto biasa sekitar 0,2 MB);
  - **proses anak tidak menerima rahasia**: lingkungannya dikosongkan lalu diisi daftar izin saja
    (`PATH`, `LD_LIBRARY_PATH`, variabel sistem Windows, `PREVIEW_DEBUG_MEM`, dan pengaturan
    thread/malloc). `DATABASE_URL`, `DISCORD_BOT_TOKEN`, `ADMIN_PASSWORD`, dan `APP_KEY` tidak
    diteruskan. laravel-rust membaca `.env` dari folder kerja, jadi proses anak berjalan di folder
    kosong baru yang dihapus setelah selesai;
  - browser menunggu paling lama 20 detik. Lewat dari itu proses anak **dibunuh**, lalu browser
    mendapat 504 "Preview terlalu lama". Kunci preview dan slot render baru dilepas setelah
    proses anak benar-benar berhenti, jadi preview berikutnya bisa langsung jalan. Kalau proses
    itu belum berhenti juga dalam 5 detik, kuncinya dilepas di latar belakang dan permintaan
    berikutnya mendapat 429 "Preview sebelumnya masih diselesaikan, coba lagi sebentar";
  - di Linux proses anak dibatasi memori datanya (RLIMIT_DATA, default 256 MB, diatur dengan
    `PREVIEW_MEMORY_LIMIT_MB`, `0` = tanpa batas memori) dan waktu CPU (RLIMIT_CPU 25 detik).
    RLIMIT_AS hanya pengaman longgar, 4 kali batas data dan paling kecil 1 GB, karena ikut
    menghitung alamat yang baru dipesan dan binary beserta font. Semua nilai diturunkan ke batas
    keras yang diwarisi dari container. Dengan `PREVIEW_DEBUG_MEM=1` proses anak melaporkan
    VmPeak, VmHWM, dan VmData sesudah render, dan server mencatatnya di log. Proses anak
    yang mati tanpa hasil (kehabisan memori, sinyal, crash) menjadi 422 "Template terlalu berat
    untuk dirender (batas memori/waktu)". Di Windows dan sistem lain hanya ada batas waktu;
  - dokumen Typst lebih dari 120 halaman ditolak setelah kompilasi, sebelum ekspor PDF (bot dan
    preview);
  - template Word: tiap berkas di dalam ZIP paling besar 20 MB setelah dibuka, semuanya 30 MB;
  - maksimal 6 foto;
  - schema dan source maksimal 200 KB.
- Preview tidak menyimpan apa pun dan tidak menulis `generation_logs`.

### 5. Teks dan bahasa

Semua teks bahasa Indonesia, kalimat biasa. Tombol menyebut aksinya ("Simpan isian", "Preview",
"Buat versi baru"), dan pesan sukses memakai kata yang sama ("Isian tersimpan").

### 6. Sisa dari pekerjaan 2

1. YAML basi menimpa pola nama file: selesai lewat bagian 3.
2. Mengganti format output sehingga tidak ada template aktif yang cocok: simpan tetap boleh,
   tapi flash memberi peringatan bahwa versi tidak muncul di /start (teks sama dengan peringatan
   toggle template).
3. Label prefill saat upload: prefill per format. Saat file dipilih, JS mengisi label dengan label
   template aktif terbaru **dengan format file itu**, atau mengosongkannya kalau belum ada. Tanpa
   JS, perilaku sekarang tetap.

## Test yang diharapkan

- Semua test lama lulus. Test yang mencari teks halaman boleh disesuaikan kalau teksnya sengaja
  berubah.
- e2e preview:
  - PDF dari schema tersimpan (respons `application/pdf`, diawali `%PDF`);
  - PDF dari schema JSON belum disimpan yang punya isian dan bagian foto;
  - PDF dari `template_source` belum disimpan;
  - Typst rusak → 422 dengan pesan;
  - DOCX → lampiran `.docx`;
  - preview kedua saat yang pertama masih jalan → 429 (boleh lewat helper yang bisa diuji);
  - tidak ada baris `generation_logs` baru.
- e2e editor:
  - simpan lewat JSON (seperti yang dikirim JS) dengan isian dan bagian foto → tersimpan;
  - kunci bawaan ditolak dengan pesan;
  - `filename_template` tetap sama setelah simpan;
  - YAML yang ditampilkan tidak berisi `filename_template`.
- e2e peringatan ganti format tanpa template cocok.
- Pemeriksaan visual: screenshot semua halaman di desktop dan lebar 375 px.

## Diserahkan ke builder

- Letak CSS/JS (di layout atau file statis), nama kelas tambahan, dan susunan detail panel.
- Cara menggambar nomor di foto contoh (boleh kotak polos bernomor sederhana tanpa font).
- Teks persis selain yang ditetapkan di atas.
