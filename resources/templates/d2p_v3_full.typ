// Capture D2P (v3): judul, nama aplikasi kalau diisi, pembuat, tanggal (WIB), lalu foto selebar halaman A4.
// Ubah bebas di Web Admin (/admin): edit inline atau upload template .typ / .docx baru.
// `inputs.field_list` berisi isian yang dijawab user (key, label, value).
//
// Aturan foto (tidak pernah dipotong atau digepengkan, urutannya tetap):
// - Foto mendatar dibesarkan sampai selebar halaman.
// - Foto tegak yang berurutan disusun berdampingan sampai selebar halaman.
// - Foto yang akan terlalu tinggi, atau pecah kalau dibesarkan, tampil seukurannya di tengah.

#import sys: inputs

#let lebar-halaman = 178mm
#let jarak = 4mm
// Dua foto 4:3 selebar halaman masih muat di satu halaman.
#let tinggi-maks = 134mm
// Tangkapan layar yang di-scroll panjang boleh memakai hampir satu halaman.
#let tinggi-maks-panjang = 230mm
// Ukuran asli di layar (96 piksel per inci). Lebih besar dari ini tulisannya buram.
#let piksel = 25.4mm / 96

#set page(
  paper: "a4",
  fill: white,
  margin: (top: 12mm, bottom: 12mm, left: 16mm, right: 16mm),
)
#set text(size: 11pt)

#let rasio(foto) = foto.width / foto.height
#let bentuk(foto) = if rasio(foto) < 0.4 { "panjang" } else if rasio(foto) < 1.1 { "tegak" } else { "mendatar" }
#let batas(baris) = if bentuk(baris.first()) == "panjang" { tinggi-maks-panjang } else { tinggi-maks }
// Tinggi yang membuat satu baris foto pas selebar halaman.
#let tinggi-penuh(baris) = (lebar-halaman - jarak * (baris.len() - 1)) / baris.map(rasio).sum()
#let penuh(baris) = tinggi-penuh(baris) <= batas(baris)

#let susun(semua) = {
  let hasil = ()
  let baris = ()
  for foto in semua {
    if baris.len() > 0 and (bentuk(foto) != bentuk(baris.first()) or bentuk(foto) == "mendatar" or penuh(baris)) {
      hasil.push(baris)
      baris = ()
    }
    baris.push(foto)
  }
  if baris.len() > 0 { hasil.push(baris) }
  hasil
}

#let tinggi-baris(semua) = {
  let hasil = ()
  for (i, baris) in semua.enumerate() {
    let tinggi = calc.min(tinggi-penuh(baris), batas(baris))
    let b = bentuk(baris.first())
    // Sisa foto tegak mengikuti tinggi baris di atasnya, supaya tidak tiba-tiba lebih besar.
    if b != "mendatar" and not penuh(baris) and i > 0 and bentuk(semua.at(i - 1).first()) == b {
      tinggi = calc.min(tinggi, hasil.last())
    }
    hasil.push(tinggi)
  }
  hasil
}

#align(center)[
  #text(size: 16pt, weight: "bold")[#inputs.doc_name]
]
#v(6pt)
#for field in inputs.field_list [
  #if field.value != "" [
    #field.label: #field.value \
  ]
]
Dibuat oleh: #inputs.generated_by \
Tanggal: #inputs.generated_date #inputs.generated_time WIB
#v(10pt)

#let baris-foto = susun(inputs.photos)
#for (baris, tinggi) in baris-foto.zip(tinggi-baris(baris-foto)) {
  block(breakable: false, width: 100%, above: 0pt, below: 12pt, align(center, grid(
    columns: baris.len(),
    column-gutter: jarak,
    align: horizon,
    ..baris.map(foto => {
      let t = calc.min(tinggi, foto.height * piksel)
      image(foto.path, width: t * rasio(foto), height: t)
    }),
  )))
}
