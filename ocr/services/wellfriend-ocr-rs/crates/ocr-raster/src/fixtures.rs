//! Tiny PDFs built in memory for tests (no binary fixtures in the repo).
//! Enabled for this crate's tests and, through the `fixtures` feature, for
//! other crates' tests.

use lopdf::content::{Content, Operation};
use lopdf::{
    Dictionary, Document, EncryptionState, EncryptionVersion, Object, Permissions, Stream,
    dictionary,
};

/// One fixture page.
#[derive(Clone, Debug, Default)]
pub struct FixturePage {
    /// Text lines in Helvetica 12 pt from the top-left margin.
    pub lines: Vec<String>,
    /// Draw the text with render mode 3 (an invisible OCR layer).
    pub invisible_text: bool,
    /// A greyscale image covering the page body: (width, height, pixels).
    pub image: Option<(u32, u32, Vec<u8>)>,
    /// The page's /Rotate.
    pub rotate: i64,
}

/// A US-Letter PDF with the given pages.
pub fn pdf(pages: &[FixturePage]) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id =
        doc.add_object(dictionary! {"Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding"});
    let mut kids = Vec::new();
    for page in pages {
        let mut ops = Vec::new();
        let mut xobjects = Dictionary::new();
        if let Some((w, h, px)) = &page.image {
            let img = Stream::new(
                dictionary! {"Type" => "XObject", "Subtype" => "Image", "Width" => *w as i64, "Height" => *h as i64, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8},
                px.clone(),
            );
            let id = doc.add_object(img);
            xobjects.set("Im1", Object::Reference(id));
            ops.push(Operation::new("q", vec![]));
            ops.push(Operation::new(
                "cm",
                vec![
                    540.into(),
                    0.into(),
                    0.into(),
                    720.into(),
                    36.into(),
                    36.into(),
                ],
            ));
            ops.push(Operation::new("Do", vec!["Im1".into()]));
            ops.push(Operation::new("Q", vec![]));
        }
        if !page.lines.is_empty() {
            ops.push(Operation::new("BT", vec![]));
            ops.push(Operation::new("Tf", vec!["F1".into(), 12.into()]));
            if page.invisible_text {
                ops.push(Operation::new("Tr", vec![3.into()]));
            }
            ops.push(Operation::new("TL", vec![16.into()]));
            ops.push(Operation::new("Td", vec![72.into(), 720.into()]));
            for (i, line) in page.lines.iter().enumerate() {
                if i > 0 {
                    ops.push(Operation::new("T*", vec![]));
                }
                ops.push(Operation::new(
                    "Tj",
                    vec![Object::string_literal(line.as_str())],
                ));
            }
            ops.push(Operation::new("ET", vec![]));
        }
        let content = Content { operations: ops };
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            content.encode().unwrap_or_default(),
        ));
        let resources =
            dictionary! {"Font" => dictionary! {"F1" => font_id}, "XObject" => xobjects};
        let mut page_dict = dictionary! {"Type" => "Page", "Parent" => pages_id, "Contents" => content_id, "Resources" => resources, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()]};
        if page.rotate != 0 {
            page_dict.set("Rotate", page.rotate);
        }
        kids.push(Object::Reference(doc.add_object(page_dict)));
    }
    let count = kids.len() as i64;
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {"Type" => "Pages", "Kids" => kids, "Count" => count}),
    );
    let catalog = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    doc.trailer.set("Root", catalog);
    doc.trailer.set(
        "ID",
        Object::Array(vec![
            Object::string_literal(b"0123456789abcdef".to_vec()),
            Object::string_literal(b"0123456789abcdef".to_vec()),
        ]),
    );
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap_or_default();
    out
}

/// The same document encrypted (RC4, 128-bit) with a user and an owner password.
pub fn encrypt(bytes: &[u8], user_password: &str, owner_password: &str) -> Vec<u8> {
    let mut doc = Document::load_mem(bytes).expect("fixture parses");
    let version = EncryptionVersion::V2 {
        document: &doc,
        owner_password,
        user_password,
        key_length: 128,
        permissions: Permissions::default(),
    };
    let state = EncryptionState::try_from(version).expect("encryption state");
    doc.encrypt(&state).expect("encrypts");
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("saves");
    out
}

/// A page with a few lines of ordinary text.
pub fn text_page(lines: &[&str]) -> FixturePage {
    FixturePage {
        lines: lines.iter().map(|s| s.to_string()).collect(),
        ..FixturePage::default()
    }
}
