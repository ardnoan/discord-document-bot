# Dukungan Telegram

Tanggal: 2026-12-22 · Status: akun terpisah per platform dipilih user; sisanya keputusan pelaksana
("lanjut kerjakan")

## Tujuan

- Alur yang sama di Telegram: `/start` → pilih versi dan template → isian → foto → Create Doc.
- Dokumen, template, nama file, whitelist, log, dan admin dipakai bersama.
- Bot Discord tidak berubah perilakunya. Tanpa `TELEGRAM_BOT_TOKEN`, bagian Telegram tidak jalan.

**Bukan tujuan:** menautkan akun Discord dan Telegram, melanjutkan draft lintas platform, perintah
admin di Telegram (pakai web admin), dan pemakaian di grup Telegram.

## Keputusan

1. **Identitas tanpa migrasi.** Kolom `discord_user_id` menyimpan kunci user: angka polos untuk
   Discord, `tg:<id>` untuk Telegram. Whitelist, draft, dan log langsung bekerja untuk keduanya, dan
   data lama tidak disentuh. `src/domain/platform.rs` satu-satunya tempat yang mengerti format ini.
2. **Inti dipisah dari adaptor.** `src/services/flow.rs` berisi alur draft, isian, foto, dan Create Doc
   tanpa mengenal platform. `bot_handler.rs` tinggal adaptor Discord, dan `telegram_bot.rs` adaptor
   Telegram. Foto diambil lewat trait `PhotoSource`.
3. **Long polling** (`getUpdates`), karena Wispbyte tidak punya HTTPS untuk webhook.
4. **Hanya chat pribadi.** Di grup, bot Telegram secara bawaan tidak menerima foto. Dokumen dikirim ke
   chat pribadi itu dan bisa diteruskan oleh user.
5. **Tanpa form.** Isian dijawab dengan mengetik; tombol "Isi" tidak ditampilkan.
6. **Tombol sekali pakai** seperti di Discord: pesan diganti dengan langkah berikutnya. Peringatan
   muncul sebagai popup.
7. **Album** yang datang bersamaan disimpan sekaligus dan dibalas satu kali.
8. **Urutan per user** dijaga dengan antrean yang sama seperti Gateway Discord.
9. **`BOT_OPEN_ACCESS` tidak berlaku di Telegram.** Bot Telegram bisa ditemukan siapa saja, jadi
   selalu lewat whitelist.
10. **Unduh dari admin lewat server** (maksimal 20 MB, batas Telegram). Alamat file Telegram memuat
    token bot, jadi browser tidak boleh diarahkan ke sana.
11. **Token tidak pernah masuk log.** Alamat API Telegram memuat token, jadi URL selalu dibuang dari
    pesan error.
12. **Gangguan:** jeda bertingkat 1–60 detik; token ditolak dicoba lagi tiap 5 menit; bentrok dua bot
    dengan token sama (409) dicatat dengan penjelasan.

## Test

Server Telegram tiruan: alur `/start` sampai dokumen terkirim, album, isian ketik dan lewati, upload
gagal lalu "Coba lagi", user di luar whitelist, grup, tombol lama, unduh dari admin, token tidak bocor
di pesan error, dan putaran polling (offset, 401, 409). Seluruh test Discord lama tetap lulus.
