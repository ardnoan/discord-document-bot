// Minimal clean template: pure white A4 page with uploaded images stacked vertically (3 fit per page).
// Customize freely in Web Admin (/admin) — edit inline or upload a new .typ / .docx template.
//
// Available `sys.inputs`:
//   - inputs.doc_name, inputs.doc_slug
//   - inputs.generated_at ("21/12/2026 14:19 WIB"), inputs.generated_date ("21/12/2026"),
//     inputs.generated_time ("14:19") — semua dalam WIB (UTC+7)
//   - inputs.generated_by (= inputs.generated_by_name / inputs.creator.name) — otomatis dari whitelist Discord ID!
//   - inputs.generated_by_id (= inputs.creator.id), inputs.generated_by_username, inputs.generated_by_role
//   - inputs.fields      (Dict of metadata key -> value, if configured in Web Admin)
//   - inputs.field_list  (Array of { key, label, value })
//   - inputs.photos      (Array of { index, path, section_key, section_label, caption, width, height })
//   - inputs.sections    (Array of { key, label, photos: [...] })

#import sys: inputs

#set page(
  paper: "a4",
  fill: white,
  margin: (top: 16mm, bottom: 16mm, left: 16mm, right: 16mm),
)

#for photo in inputs.photos [
  #block(breakable: false, width: 100%, above: 0pt, below: 12pt)[
    #align(center)[
      #image(photo.path, width: 100%, height: 82mm, fit: "contain")
    ]
  ]
]
