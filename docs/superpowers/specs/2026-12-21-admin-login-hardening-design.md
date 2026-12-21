# Pengamanan login Web Admin

Tanggal: 2026-12-21 · Status: menunggu persetujuan

## Kenapa

Bot sudah online di Wispbyte, dan `/admin` bisa diakses lewat HTTP biasa di IP publik
(`78.154.103.30:13646`). Saat ini ada tiga celah:

1. Kalau `ADMIN_PASSWORD` tidak diisi, password admin otomatis `admin123`
   (`src/config/services.rs`).
2. Login tidak membatasi jumlah percobaan, jadi password bisa ditebak terus-menerus.
3. `src/app.rs` memanggil `trust_proxies(["*"])`, jadi header `X-Forwarded-For` dari siapa
   pun dipercaya. Pembatasan per IP bisa diakali dengan mengarang IP.

## Tujuan

- Password admin yang lemah atau kosong tidak pernah bisa dipakai login.
- Tebak-tebakan password diperlambat sampai tidak praktis.
- IP klien yang dipakai untuk pembatasan tidak bisa dipalsukan di Wispbyte.

**Bukan tujuan:** HTTPS, login admin per user (misalnya lewat Discord), atau 2FA. Itu bisa
dibahas terpisah.

**Anti-tujuan:** perbaikan ini tidak boleh mematikan bot Discord. Salah isi env cukup
mengunci `/admin`.

## Pendekatan

Dipertimbangkan untuk password lemah:

- (a) Bot menolak start. Paling tegas, tapi salah isi env ikut mematikan bot Discord.
- **(b) Bot tetap jalan, login `/admin` dikunci. Dipilih user:** layanan utama tetap hidup.

Untuk pembatasan percobaan dan proxy hanya ada satu cara yang masuk akal: modul bawaan
`laravel::rate_limit` dan `try_trust_proxies` dari env.

## Desain

1. **Password admin**
   - Default `admin123` dihapus; default jadi string kosong.
   - Password dianggap *tidak aman* kalau kosong, sama dengan `admin123` atau
     `change-me-strong-password` (placeholder `.env.example`), atau kurang dari 12 karakter.
   - Saat boot proses `serve`, kalau tidak aman: log `WARN` "ADMIN_PASSWORD belum aman,
     login /admin dikunci".
   - Halaman login menampilkan pesan yang sama dan setiap submit ditolak tanpa membandingkan
     password.
2. **Batas percobaan login**
   - Maksimal 5 percobaan gagal per 15 menit per IP klien (`laravel::rate_limit`, store
     memory; satu proses sudah cukup). Limiter bawaan bersifat bertahap (GCRA): 5 percobaan
     sekaligus, lalu 1 percobaan baru tiap 3 menit, sekitar 20 per jam per IP. Jadi pesan
     kunci menyebut "3 menit", bukan 15. Diterima setelah review.
   - Setelah batas: pesan "Terlalu banyak percobaan login. Coba lagi dalam N menit."
     Password tidak diperiksa sama sekali selama terkunci.
   - Login berhasil menghapus hitungan untuk IP itu.
3. **Proxy tepercaya**
   - `trust_proxies(["*"])` diganti env `TRUSTED_PROXIES` (daftar IP/CIDR dipisah koma, boleh
     `*`). Default kosong = tidak memercayai proxy mana pun.
   - Nilai tidak valid: log peringatan dan tetap tidak memercayai proxy (`try_trust_proxies`).
   - `render.yaml` diisi `TRUSTED_PROXIES=*` karena Render berada di belakang proxy.
     `.env.example` dan README diperbarui.

## Dampak ke deploy

Wispbyte tidak perlu diubah: password sekarang 12 karakter dan tidak ada proxy. Render perlu
env baru, dan sudah ditulis di `render.yaml`.

## Diserahkan ke builder

Letak fungsi pemeriksa password dan teks persis pesan error (bahasa Indonesia, kalimat
biasa). Unit test untuk aturan password lemah dan parsing `TRUSTED_PROXIES`.
