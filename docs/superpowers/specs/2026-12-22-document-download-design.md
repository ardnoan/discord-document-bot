# Unduh ulang dokumen dari admin

Tanggal: 2026-12-22 · Status: disetujui user

## Kenapa

Bot mencatat bahwa dokumen pernah dibuat (`generation_logs`), tapi tidak mencatat di mana file-nya.
Admin harus mencari pesan di Discord untuk mengambil dokumen lama.

## Tujuan

- Setiap dokumen yang berhasil dikirim bisa diunduh lagi dari halaman Log dan daftar "Dokumen
  terbaru" di dashboard.
- Tidak menambah pemakaian RAM server (512 MB) dan hampir tidak menambah isi database.
- Catatan lokasi file netral platform, supaya Telegram bisa memakainya nanti.

**Bukan tujuan:** menyimpan salinan file; memulihkan dokumen yang dibuat sebelum fitur ini;
riwayat dokumen untuk user di Discord; pencarian atau halaman tambahan di Log.

**Anti-tujuan:** gagal mencatat lokasi tidak boleh membuat Create Doc dianggap gagal. Dokumennya
sudah sampai ke user.

## Pendekatan

- **(a) Catat lokasi pesan Discord. Dipilih user.** Hampir tanpa ruang dan memakai kode yang
  sudah ada. Kalau pesannya dihapus atau bot kehilangan akses ke channel, file tidak bisa diambil.
- (b) Simpan file di Neon. Tahan terhadap penghapusan pesan, tapi memakai sekitar 0,4 MB per
  dokumen dan perlu pembersihan berkala.

## Desain

1. **Data** (migrasi aditif pada `generation_logs`, semua nullable): `filename`, `file_size`
   (byte), `file_platform` (`discord`), dan `file_ref` (JSON; untuk Discord berisi `channel_id`,
   `message_id`, `attachment_id`).
2. **Pencatatan.** Ketiga jalur pengiriman (followup dari tombol, `@original` dari `/create_doc`,
   dan pesan channel dari `!create_doc`) membaca balasan Discord dan mengembalikan lokasi file.
   Lokasi disimpan bersama waktu upload. Kalau balasan tidak terbaca, dicatat `WARN` dan Create
   Doc tetap dianggap berhasil.
3. **Unduh.** `GET /admin/logs/{id}/download` di grup `require_admin`:
   - bot meminta URL terbaru lampiran itu ke Discord, lalu browser dialihkan ke sana. File tidak
     lewat server;
   - pengalihan hanya ke `https://cdn.discordapp.com` atau `https://media.discordapp.net`;
   - gagal → kembali ke halaman Log dengan pesan:
     - pesan atau file sudah tidak ada: "Pesan dokumen ini sudah dihapus di Discord."
     - bot tidak punya akses: "Bot tidak bisa membaca channel tempat dokumen ini dikirim."
     - lainnya: "Discord tidak bisa dihubungi. Coba lagi sebentar."
4. **Tampilan** (gaya RPG yang ada): tombol "Unduh" pada baris yang punya lokasi. Baris berhasil
   tanpa lokasi menampilkan teks "Tidak tercatat". Baris gagal tidak menampilkan apa pun.
5. **Test.** Alamat API Discord dibuat bisa diganti di test, lalu dipakai server tiruan lokal.
   Ini sekaligus menguji alur Create Doc dari awal sampai file terkirim, yang sejauh ini belum
   pernah diuji otomatis:
   - followup publik terkirim, pesan langkah berubah, draft `completed`, lokasi tersimpan;
   - upload gagal → draft kembali dan tombol "Coba lagi" muncul;
   - unduh: berhasil, pesan dihapus (404), tanpa akses (403), dan host asing ditolak.

## Dampak deploy

Satu migrasi aditif, jalan otomatis saat restart. Slash command tidak berubah. Bot perlu izin
"View Channel" dan "Read Message History" di channel tempat dokumen dikirim.
