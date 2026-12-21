// D2P v2: judul, nama pembuat, tanggal (WIB), lalu foto 3 per halaman A4.
// Ubah bebas di Web Admin (/admin): edit inline atau upload template .typ / .docx baru.
//
// Available `sys.inputs` (sama seperti d2p_starter.typ):
//   - inputs.doc_name, inputs.doc_slug
//   - inputs.generated_at ("21/12/2026 14:19 WIB"), inputs.generated_date ("21/12/2026"),
//     inputs.generated_time ("14:19") — semua dalam WIB (UTC+7)
//   - inputs.generated_by (= inputs.generated_by_name / inputs.creator.name) — dari whitelist
//   - inputs.photos      (Array of { index, path, section_key, section_label, caption, width, height })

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
