# Tombol Discord sekali pakai

Tanggal: 2026-12-21 · Status: disetujui user

## Kenapa

User menemukan bahwa tombol di pesan bot masih bisa ditekan lagi setelah dipakai. Penyebabnya:
setiap klik tombol dibalas dengan pesan **baru** (interaction response type 4), sedangkan pesan
lama beserta tombolnya tetap aktif. Akibatnya, tombol lama ("Bagian berikutnya", "Lewati",
"Isi data", "Create Doc") bisa ditekan lagi. Langkah jadi kacau, dan Create Doc bisa terpanggil
dua kali. User ingin "satu tombol, satu aksi".

## Desain (pendekatan tunggal yang masuk akal)

- **Setiap klik tombol mengganti pesan tempat tombol itu berada** (response type 7,
  UPDATE_MESSAGE). Isinya langkah berikutnya beserta tombol baru. Tombol lama hilang.
  - Berlaku untuk semua tombol komponen: navigasi bagian foto, lewati, tombol lama `start_doc:`,
    dan lainnya.
  - Pesan dan balasan error tetap ephemeral type 4. Contohnya: tombol tidak dikenal, tidak ada
    draft aktif, atau validasi gagal sebelum Create Doc. Tombol di pesan asal tetap, supaya user
    bisa memperbaiki dan mencoba lagi.
- **"Isi data"** tetap membuka modal (type 9). Modal submit yang berasal dari tombol pesan
  dibalas dengan type 7, sehingga pesan asal diganti dengan langkah berikutnya.
- **"Create Doc"**:
  - Klik dibalas type 7 berisi "Sedang menyusun dokumen…" tanpa tombol. Ini menggantikan
    deferred type 5 yang membuat pesan baru. Draft langsung dikunci ke status `generating`
    dengan UPDATE bersyarat; klik kedua yang kalah cepat (atau `/create_doc`) dibalas ephemeral
    "Dokumen sedang disusun.".
  - Dokumen hasil tetap **publik dan permanen**. Kalau berhasil, pekerjaan latar mengirim file
    PDF/DOCX beserta ringkasan seperti sekarang sebagai followup baru yang **tidak ephemeral**
    (`POST /webhooks/{application_id}/{token}` tanpa flags 64). Setelah file terkirim, pesan
    langkah (`@original`, ephemeral) diganti menjadi "Dokumen selesai ✓ — file dikirim di
    bawah." tanpa tombol.
  - Draft baru ditandai `completed` setelah file sampai di Discord. Kalau penyusunan atau
    pengiriman gagal, draft dikembalikan ke status pengumpulan dan `@original` diganti dengan
    pesan error serta tombol "Coba lagi" (`create_doc:<session_id>`). Tombol itu hanya muncul
    kalau draft memang bisa dicoba lagi (misalnya tidak untuk "Draft aktif tidak ditemukan").
    "Coba lagi" hanya mengklaim draft yang namanya ada di tombol itu. Draft itu harus milik user
    yang menekan dan masih dalam status pengumpulan. Kalau tidak, user mendapat balasan ephemeral
    "Draft ini sudah tidak aktif. Jalankan /start lagi.", jadi tombol lama tidak menyusun draft
    baru hasil `/start`. Tombol `create_doc` biasa di pesan langkah tetap memakai draft aktif.
  - Draft yang macet di `generating` (proses mati di tengah penyusunan) dipulihkan dengan dua cara:
    - `bot:seed`, yang berjalan sebelum server di setiap deploy, mengembalikan semua draft
      `generating` ke `collecting_fields` (kalau langkahnya field) atau `collecting_photos`.
      Jumlahnya dicatat di satu baris log INFO. Hanya `bot:seed` yang melakukannya. Perintah konsol
      lain (misalnya `bot:register` dari laptop ke database produksi) tidak boleh, karena server
      yang sedang hidup mungkin sedang menyusun dokumen.
    - Create Doc boleh mengklaim draft `generating` yang `updated_at`-nya lebih dari 15 menit
      lalu, dengan UPDATE bersyarat. Klaim, pelepasan, dan penyelesaian selalu memperbarui
      `updated_at`, jadi klaim yang masih baru tetap dibalas "Dokumen sedang disusun.".
  - Caption publik (followup file, file `!create_doc`, dan edit `@original` dengan file) dikirim
    dengan `allowed_mentions: {"parse": []}`. Isian user seperti `@everyone` tidak memanggil
    siapa pun.
  - `/create_doc` tetap seperti sekarang: deferred type 5 publik, lalu file mengisi pesan itu.
- **Pengecualian:** menu `!start` yang dikirim ke channel (pesan non-ephemeral, `message.flags`
  tanpa 64) tetap bisa dipakai banyak orang. Memilih dari menu itu dibalas type 4 ephemeral,
  seperti sekarang. Menu `/start` ephemeral sudah diganti dengan type 7 (commit 0a90376).
- Perintah teks Gateway (`!status`, `!create_doc`, …) tetap mengirim pesan channel seperti
  sekarang. Pesan channel itu publik, jadi tidak pernah ditimpa: tombol dan modal dari pesan
  non-ephemeral dibalas type 4 ephemeral berisi langkah berikutnya. Type 7 hanya dipakai kalau
  pesan asal ephemeral (`message.flags` berisi 64).
- Tombol atau modal dari langkah yang sudah lewat (`open_field:X`, `skip_field:X`, modal untuk
  X, padahal langkah aktif bukan X) dibalas ephemeral "Langkah ini sudah lewat. Lanjutkan dari
  pesan terbaru.".

## Batasan

- Daftar slash command tidak berubah (tidak perlu `bot:register`).
- Mode webhook dan Gateway memakai handler yang sama.
- Discord menerima type 7 untuk interaksi komponen dan untuk modal submit yang dibuka dari
  komponen pesan.

## Test yang diharapkan

- Setiap jenis tombol yang sukses dibalas `type: 7` dengan komponen langkah berikutnya.
- Error dibalas type 4 ephemeral.
- Modal submit dari tombol dibalas type 7.
- Create Doc dibalas type 7 tanpa komponen, dan pekerjaan latar ditandai berasal dari tombol
  (file dikirim sebagai followup publik). Create Doc kedua saat draft `generating` ditolak.
- Tombol dan modal dari pesan non-ephemeral (flags 0) dibalas type 4 ephemeral.
- Tombol dan modal langkah lama ditolak.
- Pilihan dari menu `!start` non-ephemeral tetap type 4.
