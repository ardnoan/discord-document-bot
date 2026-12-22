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
- Di `serve`, bot tidak pernah berhenti mencoba: begitu penyebabnya diperbaiki, bot tersambung lagi
  sendiri.

**Bukan tujuan:** sharding, menyimpan sesi antar-restart, atau mengubah cara event ditangani
(kecuali urutan pesan, lihat butir 7).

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
   | close code 4004, 4010, 4011, 4012, 4013, 4014 | sesi dibuang, `ERROR` dengan penyebab dan cara memperbaikinya. Di `serve`: coba lagi setiap 5 menit, `ERROR` yang sama paling sering sekali per jam (di antaranya `WARN`), web admin tetap jalan. `bot:gateway`: berhenti dengan error |
   | HTTP 401 dari `/gateway/bot` | sama dengan 4004 |
   | RESUME tidak pernah dijawab pada 5 koneksi beruntun, atau 8 kali sambung ulang beruntun tanpa koneksi yang stabil | sesi dibuang, IDENTIFY baru lewat `/gateway/bot` |

3. **Jeda bertingkat** untuk kegagalan beruntun: 0, 1, 2, 5, 10, 30, lalu 60 detik, ditambah acak
   kecil. Kembali ke awal hanya kalau koneksi bertahan minimal 60 detik setelah READY atau RESUMED,
   supaya koneksi yang langsung putus lagi tidak diulang tanpa jeda.
4. **Heartbeat:** detak pertama diacak sesuai anjuran Discord. Kalau detak sebelumnya belum dibalas
   saat detak berikutnya tiba, koneksi diputus dan dilanjutkan dengan RESUME. Koneksi juga dianggap
   putus kalau 60 detik setelah HELLO belum ada READY, RESUMED, atau event yang diputar ulang.
5. **Jatah sesi:** `session_start_limit.remaining` dari `/gateway/bot` diperiksa sebelum IDENTIFY.
   Kalau sisanya 5 atau kurang, bot mencatat `WARN` dan menunggu sampai `reset_after` (60 detik kalau
   tidak ada, paling lama 1 jam), lalu memeriksa lagi.
6. **Log:** "Gateway RESUMED" beserta lama terputus. Token dan session id tidak pernah dicatat.
7. **Urutan pesan:** pesan dari user yang sama ditangani satu per satu sesuai urutan datang, karena
   event yang diputar ulang tiba sekaligus. Satu pesan menahan pesan berikutnya paling lama 60 detik.
   Tombol dan slash command tidak ikut antre karena batas balasnya 3 detik.
8. **Panic** di koneksi Gateway pada `serve` dicatat sebagai `ERROR`, lalu dijalankan lagi setelah
   60 detik.

## Test

Server WebSocket tiruan di 127.0.0.1: RESUME setelah op 7, setelah koneksi putus, dan setelah
heartbeat tidak dibalas; event yang diputar ulang ditangani tepat satu kali; op 9 kedua jenis;
sesi yang tidak pernah dijawab diganti; koneksi yang langsung putus lagi diberi jeda; close code
fatal berhenti di `bot:gateway` dan dicoba lagi sampai pulih di `serve`; jawaban dan foto yang
diputar ulang ditangani berurutan; jeda bertingkat dan jatah sesi sebagai unit test.

## Batasan yang tetap ada

Discord memberi waktu 3 detik untuk membalas tombol. Foto dan pesan selalu selamat, tapi tombol yang
ditekan saat penyambungan ulang lebih lama dari itu tetap menampilkan "interaction failed" dan perlu
ditekan lagi.
