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
    deferred type 5 yang membuat pesan baru.
  - Pekerjaan latar mengedit pesan yang sama (`@original` milik interaksi komponen itu). Kalau
    berhasil, isinya diganti dengan file hasil dan ringkasan seperti sekarang. Kalau gagal,
    isinya diganti dengan pesan error dan tombol "Coba lagi" (`create_doc`).
  - Klik kedua tidak mungkin terjadi karena tombolnya sudah hilang.
- **Pengecualian:** menu `!start` yang dikirim ke channel (pesan non-ephemeral, `message.flags`
  tanpa 64) tetap bisa dipakai banyak orang. Memilih dari menu itu dibalas type 4 ephemeral,
  seperti sekarang. Menu `/start` ephemeral sudah diganti dengan type 7 (commit 0a90376).
- Perintah teks Gateway (`!status`, `!create_doc`, …) tetap mengirim pesan channel seperti
  sekarang. Tombol di pesan itu mengikuti aturan type 7 di atas.

## Batasan

- Daftar slash command tidak berubah (tidak perlu `bot:register`).
- Mode webhook dan Gateway memakai handler yang sama.
- Discord menerima type 7 untuk interaksi komponen dan untuk modal submit yang dibuka dari
  komponen pesan.

## Test yang diharapkan

- Setiap jenis tombol yang sukses dibalas `type: 7` dengan komponen langkah berikutnya.
- Error dibalas type 4 ephemeral.
- Modal submit dari tombol dibalas type 7.
- Create Doc dibalas type 7 tanpa komponen, dan pekerjaan latar ditandai untuk mengedit pesan
  asal.
- Pilihan dari menu `!start` non-ephemeral tetap type 4.
