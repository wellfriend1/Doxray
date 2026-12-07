//! `PDFDocument` and `PDFPage` for the drawing calls the Wellfriend
//! documents make, with pdf-lib's object numbering, resource names and
//! operators, and `save()`'s `PDFStreamWriter` layout (object streams of up to
//! 50 objects and a cross-reference stream).

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{Datelike, NaiveDateTime, Timelike};

use super::deflate::deflate;
use super::font::StandardFont;
use super::object::{Dict, Obj, hex_text, number_to_string, write_stream};

/// `PageSizes.A4`.
pub const A4: [f64; 2] = [595.28, 841.89];

const PDF_LIB: &str = "pdf-lib (https://github.com/Hopding/pdf-lib)";
const OBJECTS_PER_STREAM: usize = 50;

/// An object number and its serialised body.
type Serialised = (u32, Vec<u8>);

/// `rgb(red, green, blue)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgb(pub f64, pub f64, pub f64);

pub fn rgb(red: f64, green: f64, blue: f64) -> Rgb {
    Rgb(red, green, blue)
}

/// A PNG as `PngEmbedder` writes it: the decoded size and the Flate-encoded
/// RGB and alpha channels. Encoding is deterministic, so a caller may keep one
/// value for the same image bytes and embed it in many documents.
pub struct EmbeddablePng {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
    alpha: Option<Vec<u8>>,
}

impl EmbeddablePng {
    /// `PngEmbedder.for(bytes)` (the channels are encoded here rather than at
    /// `save()`; the bytes are the same).
    pub fn from_png(bytes: &[u8]) -> Result<Self, String> {
        let decoded = super::png::decode(bytes)?;
        Ok(Self {
            width: decoded.width,
            height: decoded.height,
            rgb: deflate(&decoded.rgb),
            alpha: decoded.alpha.as_deref().map(deflate),
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }
}

/// A font embedded with `embedFont(StandardFonts.*)`.
#[derive(Debug, Clone, Copy)]
pub struct FontRef {
    pub font: StandardFont,
    number: u32,
}

/// An image embedded with `embedPng`.
#[derive(Debug, Clone, Copy)]
pub struct ImageRef {
    number: u32,
}

/// `page.drawText(text, { x, y, font, size, color })`.
pub struct TextOptions {
    pub x: f64,
    pub y: f64,
    pub font: FontRef,
    pub size: f64,
    pub color: Rgb,
}

/// `page.drawRectangle({ x, y, width, height, color, borderColor, borderWidth })`.
pub struct RectangleOptions {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub color: Option<Rgb>,
    pub border_color: Option<Rgb>,
    pub border_width: f64,
}

/// `page.drawLine({ start, end, thickness, color })`.
pub struct LineOptions {
    pub start: (f64, f64),
    pub end: (f64, f64),
    pub thickness: f64,
    pub color: Rgb,
}

/// `page.drawImage(image, { x, y, width, height })`.
pub struct ImageOptions {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy)]
enum Slot {
    PageTree,
    Catalog,
    Info,
    Font(StandardFont),
    Image(usize),
    SoftMask(usize),
    Page(usize),
    Content(usize),
}

struct Page {
    size: [f64; 2],
    /// `PDFPageLeaf.normalize()` ran: `Resources` has its `Font`, `XObject`
    /// and `ExtGState` dictionaries and the page has `Annots`.
    normalized: bool,
    fonts: Vec<(String, u32)>,
    xobjects: Vec<(String, u32)>,
    content: Option<(u32, Vec<u8>)>,
}

/// `PDFDocument.create()` and the drawing it is given.
pub struct Document {
    slots: BTreeMap<u32, Slot>,
    largest: u32,
    seed: u32,
    info: Dict,
    kids: Vec<u32>,
    pages: Vec<Page>,
    images: Vec<Arc<EmbeddablePng>>,
    fonts_to_embed: Vec<(u32, StandardFont)>,
    images_to_embed: Vec<(u32, usize)>,
}

/// `PDFString.fromDate(date)`.
fn pdf_date(at: NaiveDateTime) -> Obj {
    Obj::Str(format!(
        "D:{:04}{:02}{:02}{:02}{:02}{:02}Z",
        at.year(),
        at.month(),
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    ))
}

fn hex(value: &str) -> Obj {
    let text = hex_text(value);
    Obj::Hex(text[1..text.len() - 1].to_owned())
}

fn n(value: f64) -> String {
    number_to_string(value)
}

fn color(out: &mut Vec<u8>, value: Rgb, operator: &str) {
    out.extend_from_slice(
        format!("{} {} {} {operator}\n", n(value.0), n(value.1), n(value.2)).as_bytes(),
    );
}

/// pdf-lib's `cleanText` then `lineSplit` (`utils/strings.ts`).
fn lines_of(text: &str) -> Vec<String> {
    let cleaned: String = text
        .chars()
        .flat_map(|c| match c {
            '\t' | '\u{85}' | '\u{2028}' | '\u{2029}' => "    ".chars().collect::<Vec<_>>(),
            '\u{8}' | '\u{b}' => Vec::new(),
            other => vec![other],
        })
        .collect();
    cleaned
        .split(['\n', '\u{c}', '\r', '\u{b}'])
        .map(str::to_owned)
        .collect()
}

impl Document {
    /// `PDFDocument.create()`: the page tree, the catalog and the information
    /// dictionary (`updateInfoDict()`, with `now` as the clock).
    pub fn create(now: NaiveDateTime) -> Self {
        let mut document = Self {
            slots: BTreeMap::new(),
            largest: 0,
            seed: 1,
            info: Dict::new(),
            kids: Vec::new(),
            pages: Vec::new(),
            images: Vec::new(),
            fonts_to_embed: Vec::new(),
            images_to_embed: Vec::new(),
        };
        document.register(Slot::PageTree);
        document.register(Slot::Catalog);
        document.register(Slot::Info);
        document.info.set("Producer", hex(PDF_LIB));
        document.info.set("ModDate", pdf_date(now));
        document.info.set("Creator", hex(PDF_LIB));
        document.info.set("CreationDate", pdf_date(now));
        document
    }

    fn next_ref(&mut self) -> u32 {
        self.largest += 1;
        self.largest
    }

    fn register(&mut self, slot: Slot) -> u32 {
        let number = self.next_ref();
        self.slots.insert(number, slot);
        number
    }

    /// `SimpleRNG.nextInt()` (seed 1): V8's `Math.sin`, which is fdlibm's.
    fn next_random(&mut self) -> f64 {
        let x = libm::sin(f64::from(self.seed)) * 10000.0;
        self.seed += 1;
        x - x.floor()
    }

    /// `PDFDict.uniqueKey(tag)`: `addRandomSuffix(tag, 10)` until unused.
    fn unique_key(&mut self, tag: &str, existing: impl Fn(&str) -> bool) -> String {
        loop {
            let key = format!("{tag}-{}", (self.next_random() * 1e10).floor() as u64);
            if !existing(&key) {
                return key;
            }
        }
    }

    /// `pdf.embedFont(StandardFonts.*)`.
    pub fn embed_font(&mut self, font: StandardFont) -> FontRef {
        let number = self.next_ref();
        self.fonts_to_embed.push((number, font));
        FontRef { font, number }
    }

    /// `pdf.embedPng(bytes)` for an already decoded image.
    pub fn embed_png(&mut self, image: Arc<EmbeddablePng>) -> ImageRef {
        let index = self.images.len();
        self.images.push(image);
        let number = self.next_ref();
        self.images_to_embed.push((number, index));
        ImageRef { number }
    }

    /// `pdf.addPage([width, height])`; returns the page index.
    pub fn add_page(&mut self, size: [f64; 2]) -> usize {
        let index = self.pages.len();
        let number = self.register(Slot::Page(index));
        self.pages.push(Page {
            size,
            normalized: false,
            fonts: Vec::new(),
            xobjects: Vec::new(),
            content: None,
        });
        self.kids.push(number);
        index
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// `page.getContentStream()`: the page's content stream, registered on
    /// first use (`addContentStream` normalises the page).
    fn content(&mut self, page: usize) -> &mut Vec<u8> {
        if self.pages[page].content.is_none() {
            let number = self.register(Slot::Content(page));
            self.pages[page].normalized = true;
            self.pages[page].content = Some((number, Vec::new()));
        }
        &mut self.pages[page].content.as_mut().expect("content stream").1
    }

    /// `page.drawText(text, options)`.
    pub fn draw_text(
        &mut self,
        page: usize,
        text: &str,
        options: &TextOptions,
    ) -> Result<(), String> {
        let fonts = &self.pages[page].fonts;
        let taken: Vec<String> = fonts.iter().map(|(key, _)| key.clone()).collect();
        let key = self.unique_key(options.font.font.name(), |key| {
            taken.iter().any(|k| k == key)
        });
        self.pages[page].normalized = true;
        self.pages[page]
            .fonts
            .push((key.clone(), options.font.number));
        let lines = lines_of(text)
            .iter()
            .map(|line| options.font.font.encode(line))
            .collect::<Result<Vec<_>, _>>()?;
        let mut name = Vec::new();
        Obj::name(&key).write(&mut name);
        let out = self.content(page);
        out.extend_from_slice(b"q\nBT\n");
        color(out, options.color, "rg");
        out.extend_from_slice(&name);
        out.extend_from_slice(format!(" {} Tf\n24 TL\n", n(options.size)).as_bytes());
        out.extend_from_slice(format!("1 0 0 1 {} {} Tm\n", n(options.x), n(options.y)).as_bytes());
        for codes in lines {
            out.push(b'<');
            for code in codes {
                out.extend_from_slice(format!("{code:02X}").as_bytes());
            }
            out.extend_from_slice(b"> Tj\nT*\n");
        }
        out.extend_from_slice(b"ET\nQ\n");
        Ok(())
    }

    /// `page.drawRectangle(options)`.
    pub fn draw_rectangle(&mut self, page: usize, options: &RectangleOptions) {
        let fill = if options.color.is_none() && options.border_color.is_none() {
            Some(rgb(0.0, 0.0, 0.0))
        } else {
            options.color
        };
        let out = self.content(page);
        out.extend_from_slice(b"q\n");
        if let Some(fill) = fill {
            color(out, fill, "rg");
        }
        if let Some(border) = options.border_color {
            color(out, border, "RG");
        }
        let (w, h) = (n(options.width), n(options.height));
        out.extend_from_slice(
            format!(
                "{} w\n[] 0 d\n1 0 0 1 {} {} cm\n1 0 0 1 0 0 cm\n1 0 0 1 0 0 cm\n0 0 m\n0 {h} l\n{w} {h} l\n{w} 0 l\nh\n",
                n(options.border_width),
                n(options.x),
                n(options.y)
            )
            .as_bytes(),
        );
        let paint =
            if fill.is_some() && options.border_width != 0.0 && !options.border_width.is_nan() {
                "B"
            } else if fill.is_some() {
                "f"
            } else if options.border_color.is_some() {
                "S"
            } else {
                "h"
            };
        out.extend_from_slice(format!("{paint}\nQ\n").as_bytes());
    }

    /// `page.drawLine(options)`.
    pub fn draw_line(&mut self, page: usize, options: &LineOptions) {
        let out = self.content(page);
        out.extend_from_slice(b"q\n");
        color(out, options.color, "RG");
        let (x1, y1) = (n(options.start.0), n(options.start.1));
        out.extend_from_slice(
            format!(
                "{} w\n[] 0 d\n{x1} {y1} m\n{x1} {y1} m\n{} {} l\nS\nQ\n",
                n(options.thickness),
                n(options.end.0),
                n(options.end.1)
            )
            .as_bytes(),
        );
    }

    /// `page.drawImage(image, options)`.
    pub fn draw_image(&mut self, page: usize, image: ImageRef, options: &ImageOptions) {
        let taken: Vec<String> = self.pages[page]
            .xobjects
            .iter()
            .map(|(key, _)| key.clone())
            .collect();
        let key = self.unique_key("Image", |key| taken.iter().any(|k| k == key));
        self.pages[page].normalized = true;
        self.pages[page].xobjects.push((key.clone(), image.number));
        let mut name = Vec::new();
        Obj::name(&key).write(&mut name);
        let out = self.content(page);
        out.extend_from_slice(
            format!(
                "q\n1 0 0 1 {} {} cm\n1 0 0 1 0 0 cm\n{} 0 0 {} 0 0 cm\n1 0 0 1 0 0 cm\n",
                n(options.x),
                n(options.y),
                n(options.width),
                n(options.height)
            )
            .as_bytes(),
        );
        out.extend_from_slice(&name);
        out.extend_from_slice(b" Do\nQ\n");
    }

    /// `pdf.setTitle(title)`.
    pub fn set_title(&mut self, value: &str) {
        self.info.set("Title", hex(value));
    }

    /// `pdf.setSubject(subject)`.
    pub fn set_subject(&mut self, value: &str) {
        self.info.set("Subject", hex(value));
    }

    /// `pdf.setCreator(creator)`.
    pub fn set_creator(&mut self, value: &str) {
        self.info.set("Creator", hex(value));
    }

    /// `pdf.setProducer(producer)`.
    pub fn set_producer(&mut self, value: &str) {
        self.info.set("Producer", hex(value));
    }

    fn object(&self, slot: Slot, smasks: &[Option<u32>], out: &mut Vec<u8>) {
        match slot {
            Slot::PageTree => Dict::new()
                .with("Type", Obj::name("Pages"))
                .with(
                    "Kids",
                    Obj::Array(self.kids.iter().map(|kid| Obj::Ref(*kid)).collect()),
                )
                .with("Count", Obj::Number(self.kids.len() as f64))
                .write(out),
            Slot::Catalog => Dict::new()
                .with("Type", Obj::name("Catalog"))
                .with("Pages", Obj::Ref(1))
                .write(out),
            Slot::Info => self.info.write(out),
            Slot::Font(font) => font.dict().write(out),
            Slot::Page(index) => {
                let page = &self.pages[index];
                let resources = if page.normalized {
                    let refs = |entries: &[(String, u32)]| {
                        let mut dict = Dict::new();
                        for (key, number) in entries {
                            dict.set(key, Obj::Ref(*number));
                        }
                        Obj::Dict(dict)
                    };
                    Dict::new()
                        .with("Font", refs(&page.fonts))
                        .with("XObject", refs(&page.xobjects))
                        .with("ExtGState", Obj::Dict(Dict::new()))
                } else {
                    Dict::new()
                };
                let mut dict = Dict::new()
                    .with("Type", Obj::name("Page"))
                    .with("Parent", Obj::Ref(1))
                    .with("Resources", Obj::Dict(resources))
                    .with(
                        "MediaBox",
                        Obj::numbers(&[0.0, 0.0, page.size[0], page.size[1]]),
                    );
                if page.normalized {
                    dict.set("Annots", Obj::Array(Vec::new()));
                }
                if let Some((number, _)) = &page.content {
                    dict.set("Contents", Obj::Array(vec![Obj::Ref(*number)]));
                }
                dict.write(out);
            }
            Slot::Content(index) => {
                let bytes = self.pages[index]
                    .content
                    .as_ref()
                    .map(|(_, bytes)| bytes.as_slice())
                    .unwrap_or(&[]);
                write_stream(
                    Dict::new().with("Filter", Obj::name("FlateDecode")),
                    &deflate(bytes),
                    out,
                );
            }
            Slot::Image(index) => {
                let image = &self.images[index];
                let mut dict = Dict::new()
                    .with("Type", Obj::name("XObject"))
                    .with("Subtype", Obj::name("Image"))
                    .with("BitsPerComponent", Obj::Number(8.0))
                    .with("Width", Obj::Number(f64::from(image.width)))
                    .with("Height", Obj::Number(f64::from(image.height)))
                    .with("ColorSpace", Obj::name("DeviceRGB"));
                if let Some(number) = smasks[index] {
                    dict.set("SMask", Obj::Ref(number));
                }
                write_stream(
                    dict.with("Filter", Obj::name("FlateDecode")),
                    &image.rgb,
                    out,
                );
            }
            Slot::SoftMask(index) => {
                let image = &self.images[index];
                let dict = Dict::new()
                    .with("Type", Obj::name("XObject"))
                    .with("Subtype", Obj::name("Image"))
                    .with("Height", Obj::Number(f64::from(image.height)))
                    .with("Width", Obj::Number(f64::from(image.width)))
                    .with("BitsPerComponent", Obj::Number(8.0))
                    .with("ColorSpace", Obj::name("DeviceGray"))
                    .with("Decode", Obj::numbers(&[0.0, 1.0]))
                    .with("Filter", Obj::name("FlateDecode"));
                write_stream(dict, image.alpha.as_deref().unwrap_or(&[]), out);
            }
        }
    }

    /// `pdf.save()` (`useObjectStreams: true`, `addDefaultPage: true`).
    pub fn save(mut self) -> Vec<u8> {
        if self.pages.is_empty() {
            self.add_page(A4);
        }
        // flush(): fonts, then images (each soft mask registered first).
        for (number, font) in std::mem::take(&mut self.fonts_to_embed) {
            self.slots.insert(number, Slot::Font(font));
        }
        let mut smasks = vec![None; self.images.len()];
        for (number, index) in std::mem::take(&mut self.images_to_embed) {
            if self.images[index].alpha.is_some() {
                smasks[index] = Some(self.register(Slot::SoftMask(index)));
            }
            self.slots.insert(number, Slot::Image(index));
        }

        let mut out = b"%PDF-1.7\n%\x81\x81\x81\x81\n\n".to_vec();
        let mut next_number = self.largest + 1;
        // (object number, type, field 2, field 3) of the cross-reference stream.
        let mut entries: Vec<(u32, u64, u64, u64)> = vec![(0, 0, 0, 65535)];
        let mut chunks: Vec<(u32, Vec<Serialised>)> = Vec::new();
        let indirect = |number: u32, body: &[u8], out: &mut Vec<u8>| {
            out.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n\n");
        };
        for (&number, &slot) in &self.slots {
            let mut body = Vec::new();
            self.object(slot, &smasks, &mut body);
            let stream = matches!(slot, Slot::Content(_) | Slot::Image(_) | Slot::SoftMask(_));
            if stream {
                entries.push((number, 1, out.len() as u64, 0));
                indirect(number, &body, &mut out);
            } else {
                if chunks
                    .last()
                    .is_none_or(|(_, chunk)| chunk.len() % OBJECTS_PER_STREAM == 0)
                {
                    chunks.push((next_number, Vec::new()));
                    next_number += 1;
                }
                let (stream_number, chunk) = chunks.last_mut().expect("chunk");
                entries.push((number, 2, u64::from(*stream_number), chunk.len() as u64));
                chunk.push((number, body));
            }
        }
        for (stream_number, chunk) in &chunks {
            let mut offsets = String::new();
            let mut offset = 0;
            for (number, body) in chunk {
                offsets.push_str(&format!("{number} {offset} "));
                offset += body.len() + 1;
            }
            let mut contents = offsets.clone().into_bytes();
            for (_, body) in chunk {
                contents.extend_from_slice(body);
                contents.push(b'\n');
            }
            let dict = Dict::new()
                .with("Filter", Obj::name("FlateDecode"))
                .with("Type", Obj::name("ObjStm"))
                .with("N", Obj::Number(chunk.len() as f64))
                .with("First", Obj::Number(offsets.len() as f64));
            let mut body = Vec::new();
            write_stream(dict, &deflate(&contents), &mut body);
            entries.push((*stream_number, 1, out.len() as u64, 0));
            indirect(*stream_number, &body, &mut out);
        }
        let xref_number = next_number;
        next_number += 1;
        let xref_offset = out.len();
        entries.push((xref_number, 1, xref_offset as u64, 0));

        // `sizeInBytes(n)`: whole bytes of the binary digits (one for zero).
        let width = |value: u64| (64 - value.leading_zeros()).max(1).div_ceil(8) as usize;
        let widths = entries.iter().fold([0_usize; 3], |w, (_, a, b, c)| {
            [
                w[0].max(width(*a)),
                w[1].max(width(*b)),
                w[2].max(width(*c)),
            ]
        });
        let mut table = Vec::new();
        for (_, a, b, c) in &entries {
            for (value, size) in [(*a, widths[0]), (*b, widths[1]), (*c, widths[2])] {
                for byte in (0..size).rev() {
                    table.push((value >> (8 * byte)) as u8);
                }
            }
        }
        let mut index = Vec::new();
        let mut length = 0;
        for (at, (number, ..)) in entries.iter().enumerate() {
            if at == 0 {
                index.push(f64::from(*number));
            } else if number - entries[at - 1].0 > 1 {
                index.push(f64::from(length));
                index.push(f64::from(*number));
                length = 0;
            }
            length += 1;
        }
        index.push(f64::from(length));
        let dict = Dict::new()
            .with("Size", Obj::Number(f64::from(next_number)))
            .with("Root", Obj::Ref(2))
            .with("Info", Obj::Ref(3))
            .with("Filter", Obj::name("FlateDecode"))
            .with("Type", Obj::name("XRef"));
        let mut dict = dict;
        dict.set("Length", Obj::Number(0.0));
        dict.set("W", Obj::numbers(&widths.map(|w| w as f64)));
        dict.set("Index", Obj::numbers(&index));
        let encoded = deflate(&table);
        dict.set("Length", Obj::Number(encoded.len() as f64));
        let mut body = Vec::new();
        write_stream(dict, &encoded, &mut body);
        indirect(xref_number, &body, &mut out);
        out.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF").as_bytes());
        out
    }
}
