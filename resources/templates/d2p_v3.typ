// Capture D2P (v3): judul, nama aplikasi kalau diisi, pembuat, tanggal (WIB), lalu foto 3 per halaman A4.
// Ubah bebas di Web Admin (/admin): edit inline atau upload template .typ / .docx baru.
// `inputs.field_list` berisi isian yang dijawab user (key, label, value).

#import sys: inputs

#set page(
  paper: "a4",
  fill: white,
  margin: (top: 16mm, bottom: 16mm, left: 16mm, right: 16mm),
)
#set text(size: 11pt)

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

#for photo in inputs.photos [
  #block(breakable: false, width: 100%, above: 0pt, below: 12pt)[
    #align(center)[
      #image(photo.path, width: 100%, height: 82mm, fit: "contain")
    ]
  ]
]
