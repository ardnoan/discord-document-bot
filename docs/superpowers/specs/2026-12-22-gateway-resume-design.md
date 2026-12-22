# Koneksi Gateway yang melanjutkan sesi

Tanggal: 2026-12-22 · Status: disetujui user

## Kenapa

Log produksi 21–22 Desember: koneksi Gateway terputus 7 kali dalam sekitar 11 jam. Setiap kali, bot
menunggu 5 detik lalu membuat sesi baru, sehingga foto, pesan, dan tombol yang masuk di jeda itu
hilang tanpa jejak. Di kode (`src/services/discord_gateway.rs`) ada dua masalah lain:

- balasan heartbeat (op 11) tidak diperiksa, jadi koneksi yang mati diam-diam tidak ketahuan sampai
  sistem operasi memutusnya. Selama itu bot terlihat jalan tapi tidak menerima apa pun;
- kesalahan yang tidak bisa sembuh sendiri (token salah, intent belum diizinkan) diulang tiap
  5 detik tanpa henti. Discord membatasi jumlah sesi baru per hari (1.000) dan me-reset token bot
  kalau batas itu dilewati.

## Tujuan

- Pemutusan biasa tidak menghilangkan pesan, foto, atau tombol.
- Koneksi mati terdeteksi dalam waktu sekitar satu interval heartbeat (± 41 detik).
- Bot tidak pernah menghabiskan jatah sesi harian.

**Bukan tujuan:** sharding, menyimpan sesi antar-restart, atau mengubah cara event ditangani.

## Pendekatan

Mengikuti alur resmi Discord (RESUME, op 6) di kode yang ada. Alternatifnya, mengganti dengan
pustaka seperti `twilight-gateway`, tidak dipilih: menambah dependency besar untuk satu file yang
sudah jalan.

## Desain

1. **Sesi disimpan di memori:** `session_id`, `resume_gateway_url`, dan `seq` terakhir dari READY
   dan event.
2. **Setelah terputus:**

   | Penyebab | Tindakan |
   |---|---|
   | op 7, koneksi putus, heartbeat tidak dibalas, close code yang boleh dilanjutkan | sambung ke `resume_gateway_url` **tanpa jeda**, kirim RESUME |
   | op 9 `d: true` | RESUME lagi setelah 1–5 detik |
   | op 9 `d: false`, close code 4007 atau 4009 | sesi dibuang, IDENTIFY baru setelah 1–5 detik |
   | close code 4004, 4010, 4011, 4012, 4013, 4014 | berhenti mencoba, `ERROR` dengan penyebab dan cara memperbaikinya. Web admin tetap jalan |

3. **Jeda bertingkat** untuk kegagalan beruntun: 0, 1, 2, 5, 10, 30, lalu 60 detik, ditambah acak
   kecil. Kembali ke awal setelah READY atau RESUMED.
4. **Heartbeat:** detak pertama diacak sesuai anjuran Discord. Kalau detak sebelumnya belum dibalas
   saat detak berikutnya tiba, koneksi diputus dan dilanjutkan dengan RESUME.
5. **Jatah sesi:** `session_start_limit.remaining` dari `/gateway/bot` diperiksa sebelum IDENTIFY.
   Kalau sisanya 5 atau kurang, bot menunggu sampai `reset_after` dan mencatat `WARN`.
6. **Log:** "Gateway RESUMED" beserta lama terputus. Token dan session id tidak pernah dicatat.

## Test

Server WebSocket tiruan di 127.0.0.1: RESUME setelah op 7, setelah koneksi putus, dan setelah
heartbeat tidak dibalas; event yang diputar ulang ditangani tepat satu kali; op 9 kedua jenis;
close code fatal berhenti; jeda bertingkat dan jatah sesi sebagai unit test.

## Batasan yang tetap ada

Discord memberi waktu 3 detik untuk membalas tombol. Foto dan pesan selalu selamat, tapi tombol yang
ditekan saat penyambungan ulang lebih lama dari itu tetap menampilkan "interaction failed" dan perlu
ditekan lagi.
