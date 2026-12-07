# OCR output formats (`ocr-render`)

Every output is rendered by code from the canonical `ocr_core::OcrDocument`
(plan §4, §7). The crate is `services/wellfriend-ocr-rs/crates/ocr-render`.
Rendering is deterministic: the same document and inputs give identical bytes
in every format.

Customer-facing outputs name only the engine (`read-v1` or `extract-v1`).

## Entry point

```rust
ocr_render::render(&doc, &[OutputFormat::SearchablePdf, OutputFormat::Txt], &RenderInputs {
    page_images,   // BTreeMap<page_no, &PageImage>: the page as uploaded
    source_pdfs,   // BTreeMap<file_index, &[u8]>: originals of born-digital pages
    options,       // RenderOptions
}) -> OcrResult<Vec<RenderedArtifact { format, file_name, media_type, bytes }>>
```

Only the searchable PDF can fail, with `file_corrupt` or `file_encrypted`.
Each format also has its own function, such as `textract::render(&doc)` or
`pdf::render(&doc, &inputs)`.

| `outputs[]` name | File | Contents |
|---|---|---|
| `canonical_json` | `result.json` | The canonical model, compact. Field order is the declaration order. |
| `textract_json` | `result.textract.json` | `DocumentMetadata` plus `Blocks[]`: `PAGE`, `LINE`, `WORD` (`TextType`), `TABLE`, `CELL`, `MERGED_CELL`, `KEY_VALUE_SET` (`KEY`/`VALUE`), `SELECTION_ELEMENT`, `SIGNATURE` and `LAYOUT_*`. Confidence is 0–100. IDs are UUID-shaped and stable. |
| `vision_json` | `result.vision.json` | One `responses[]` entry per page: `fullTextAnnotation.pages[].blocks[].paragraphs[].words[].symbols[]`, with normalized vertices, detected languages and breaks, plus `context.pageNumber`. |
| `hocr` | `result.hocr` | XHTML: `ocr_page`, `ocr_carea` or `ocr_photo`, `ocr_par`, `ocr_line` and `ocrx_word`. Each element has `bbox` in reference-image pixels; words also have `x_wconf`. |
| `alto` | `result.alto.xml` | ALTO 4.2: `Page`, `PrintSpace`, `TextBlock`, `TextLine`, `String` (with `WC`) and `SP`, in pixels. Figures become `Illustration`. |
| `searchable_pdf` | `result.pdf` | The page images with an invisible text layer. See below. |
| `txt` | `result.txt` | Text in reading order. Tables are tab-separated and pages are separated by `\f`. |
| `markdown` | `result.md` | `#` and `##` headings, lists, pipe tables, `[x]` and `[ ]` checkboxes, and `[signature]` or `[stamp: …]` marks. There are no box comments. Extract fields come first. |
| `docx` | `result.docx` | Real headings, lists (numbered lists restart), tables with merged cells and header rows, and right-to-left paragraphs. Extract data is a closing section. |
| `xlsx` | `result.xlsx` | For Extract, `Summary` (one row per document) and `Line items`, shaped by the template's output shaping (below), then one sheet per table (`P{page}-T{n}`). Numbers are number cells and dates are date cells with a date format; the header row is frozen. |
| `csv` | `result.csv` or `result-csv.zip` | The same sheets as CSV files (`summary.csv`, `line-items.csv`, `table-001-page-1.csv`, …): UTF-8 with a BOM, CRLF line ends, zipped when there is more than one. Numbers and dates are written as the shaping shows them. |
| `html` | `result.html` | A printable page with one section per OCR page. It can overlay word boxes, with `data-*` attributes, on the page image. |

### Markdown: recognized text never becomes a link

The document's text is written as text. The Markdown renderer
(`ocr_render::markdown`) escapes every character that would make it live
Markdown: `\`, `<`, `[`, `]` and `` ` `` everywhere, `|` in table cells, and
a leading `#`, `>`, list marker or rule. A recognized `[click](https://…)`,
`![](…)`, link definition, `<https://…>` autolink or HTML tag therefore
renders literally.

GitHub Flavored Markdown also links plain text with no syntax at all (the
"Autolinks (extension)" rules): `http://`, `https://` and `ftp://` URLs,
`www.` domains, and e-mail addresses (which covers `mailto:` and `xmpp:`).
The renderer defuses each one with an invisible U+2060 WORD JOINER where
the rule needs two characters to touch:

| Recognized text | Written as | Why |
|---|---|---|
| `https://evil.example` (any `scheme://`) | `https` + U+2060 + `://evil.example` | the joiner sits between the scheme and its `:` |
| `www.evil.example` (any case), at the start or after a non-alphanumeric character | `www` + U+2060 + `.evil.example` | the joiner sits between `www` and the `.` |
| `name@evil.example` | `name` + U+2060 + `@evil.example` | the joiner sits between the address's local part and the `@` |

The page shows the same characters, but nothing links. A copy of the
text keeps the invisible joiner. A backslash escape (`https\://`) is not
enough: a viewer that looks for these links in the parsed text, after
escapes are removed (mdast-based ones such as remark-gfm), can still find
them. Viewers that guess links from a
bare domain name (`evil.example`, for example markdown-it's `linkify` option)
go beyond GFM, and the renderer does not change those names. TXT, DOCX,
HTML and the JSON formats keep the text exactly as recognized. Test:
`markdown::tests::bare_urls_www_domains_and_email_addresses_are_not_autolinked`.

### Output shaping (architecture §9.5)

A template, or a job's `shaping` option, lays out the Extract sheets of
XLSX and CSV (`ocr_core::shaping`, applied by `ocr_render::shape`):

```json
{ "columns": [{ "key": "$document", "name": "No." }, { "key": "invoice_number", "name": "Invoice" },
              { "key": "invoice_date" }, { "key": "total" }, { "key": "line_items.amount", "name": "Amount" }],
  "grain": "line_item", "date_style": "dd/mm/yyyy", "decimal": ",", "thousands": ".",
  "currency": "code", "metadata": false }
```

- `columns` (at most 100): a document field, `line_items.<column>`,
  `$document` (its number in the result), `$type` or `$pages`, each with an
  optional display name; without columns every field is a column, in order
  of first appearance. A template's field columns must be fields of its
  schema or questions (`q1`, `q2`, …) when those are known.
- `grain`: `document` (the default; `Line items` holds the document number
  and the item columns) or `line_item` (every line-item row repeats the
  document columns). `Summary` always has one row per document.
- `date_style` `iso` (default), `dd/mm/yyyy` or `mm/dd/yyyy`; `decimal` `.`
  (default) or `,`; `thousands` none (default), `,`, `.`, a space or `'`;
  `currency` `none` (default), `symbol` (`₹11,800.00`) or `code`
  (`11,800.00 INR`) on money fields, from the document's `currency`;
  `metadata` adds each field's confidence and page columns.
- Values are typed by their field's kind in the schema the document was
  extracted with (number and money as numbers, dates as dates, text as text,
  never converted). CSV shows the separators, date style and currency
  literally; XLSX keeps typed cells with matching number formats (the
  reader's spreadsheet shows its own decimal and thousands marks).
- The canonical JSON keeps its shape (every value, money as decimal
  strings, confidence and source) and names the shaping under `shaping`, so
  a corrected re-render shapes the same way.

The golden bulk merge (`crates/ocr-render/tests/golden/shaping/`, test
`shape::tests::a_bulk_merge_matches_the_golden_files`) pins the bytes;
`WF_OCR_GOLDEN_WRITE=1` rewrites it after an intended change.

### Options (`RenderOptions`)

| Option | Default | Effect |
|---|---|---|
| `include_headers_footers` | `true` | When `false`, TXT, Markdown, DOCX and HTML drop header, footer and page-number blocks. |
| `pdfa` | `false` | Writes the searchable PDF as PDF/A-2b. |
| `rtl_glyph_order` | `visual` | Sets the character order of right-to-left words in the PDF text layer. See below. |
| `html_overlay` | `false` | Shows word boxes over the page image when the image is supplied. |
| `missing_page_image` | none | With `html_overlay`, the note a page shows in place of an image that is not supplied (none: nothing is shown). |
| `default_dpi` | `72` | The resolution assumed when a page has no DPI and no PDF size. |
| `base_name` | `result` | The stem of each file name. |

## Conventions the renderers rely on

- Table cells use 0-based `row` and `col`, and spans are at least 1. The
  Textract output converts them to 1-based indexes.
- Words in a line are in reading order, including on right-to-left lines.
- A table block (`BlockKind::Table`) is matched to the page table it
  overlaps. A table that no block covers is placed by its top edge.
- A checkbox goes to the table cell it sits in. Otherwise it goes to the
  nearest line on the same row of text, and failing that to the end of the
  page.

## Searchable PDF

- **Scanned pages.** A JPEG is embedded as-is (`DCTDecode`). Other formats
  are stored losslessly as 8-bit RGB or grey (`FlateDecode`), with any
  transparency flattened onto white. The page size comes from the PDF page
  size when known, else `px × 72 / dpi`. The image is drawn turned by
  `PageSize.rotation`, so it lines up with the corrected geometry.
- **Word placement.** Each word is drawn at its own box:
  - the font size is 0.85 × the line height;
  - the baseline is 0.15 × the line height above the line bottom;
  - `Tz` makes the word's advance width equal the box width.

  A space follows every word and is stretched over the gap to the next word.
  The round-trip test checks every word's text-space box against its
  canonical box, within 1 pt.
- **Font.** One glyph-less CID font per document: Type0, Identity-H, with an
  embedded empty TrueType program and `/DW 500`. For the BMP, the CID is the
  Unicode code point. Characters beyond the BMP get CIDs D800–DFFF, which no
  real character uses, and the ToUnicode CMap maps them back.
- **Right-to-left text.** Words are always written in reading order. The
  characters inside each right-to-left word are drawn in visual order by
  default (`visual`), the order the existing `ocr-pdf` text layer writes.
  Measured on the test fixture:

  | Extractor | `logical` | `visual` |
  |---|---|---|
  | pdfminer | correct | letters reversed |
  | Poppler `pdftotext` | letters reversed | correct |
  | pypdf | letters reversed | correct |

  Poppler, pypdf and browser viewers read the default correctly. A caller that
  feeds pdfminer can ask for `logical`. Check the viewers that matter before
  launch.
- **Born-digital pages.** These pages are copied from the original PDF as
  they are, with no extra layer. References to other pages, such as link
  targets, become null. Without the original bytes, the page is drawn like a
  scanned page.

### PDF/A-2b

With `pdfa: true`, the PDF gets:

- XMP metadata with `pdfaid:part=2` and `pdfaid:conformance=B`;
- an sRGB OutputIntent with an embedded ICC v2.1 profile, generated in code
  and under 1 KB;
- a trailer `/ID`;
- no encryption, no transparency and no `Interpolate`;
- the glyph-less font embedded.

Pages copied from a born-digital PDF are not converted, so PDF/A conformance
covers only the drawn pages. A CMYK JPEG is passed through as `DeviceCMYK`,
which an sRGB OutputIntent does not allow.

**Formal validation is manual.** Run veraPDF on a sample:

```sh
verapdf --flavour 2b result.pdf
```

The automated tests check the structure only: the XMP, OutputIntent, ID,
embedded font program and missing transparency keys.

## HTML in the service, and after the page images are deleted

The OCR worker renders `html` with `html_overlay` on: the printable page
with its highlights, each page image with a box over every word
(`ocr_worker::output::service_options`).

A correction (`PATCH …/fields`) re-renders the formats that show extracted
values, HTML included, possibly days later on a result kept 30 days. The
page images are **not** kept for the result's lifetime: they live in each
page's `intake` checkpoint under the job's `stages/` prefix and are deleted with the upload 24
hours after the job finishes (architecture §15.5, `sweepers::retention`).
Keeping a thumbnail longer would keep a picture of the customer's document
past that promise, so none is stored.

So a re-render after the deletion draws each page as text only, on purpose,
and says so: in place of the image every page shows

```html
<p class="page-image-note" role="note" data-page="2" data-page-image="not-kept">Page image not included: page images are deleted 24 hours after upload, so this copy, made later from the corrected results, shows the page's text only.</p>
```

followed by its full (corrected) text, tables and checkboxes. A re-render
within the 24 hours still draws the images. The browser review follows the
same rule: it shows the scan through `GET /jobs/{id}/pages/{page}/image`
until the deletion (then `410 result_expired`) and draws the page as text,
with the same `not-kept` wording, after it. The note is the
`missing_page_image` option; the worker sets it only when the job's inputs
were deleted (`inputKey` cleared). Tests: `ocr-render` `html.rs`
`pages_without_their_image_say_the_text_only_copy_is_intended`, `ocr-worker`
`worker_db.rs`
`after_the_page_images_are_deleted_a_corrected_html_says_each_page_is_text_only`.

## Spreadsheet-injection guard

In XLSX and CSV, a text cell that starts with `=`, `+`, `-`, `@`, a tab or a
carriage return gets a leading apostrophe. A decimal string becomes a typed
number and is never prefixed. A decimal string here has an optional minus, no
leading zero and at most 15 significant digits, so IDs like `007` stay text.
