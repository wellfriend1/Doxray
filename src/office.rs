//! Source-linked Office observations. Text is decoded from the selected package
//! XML; locators never use estimated Word pagination or preview geometry.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, Cursor, Read};
use std::path::Path;

use quick_xml::events::Event;
use quick_xml::name::ResolveResult;
use quick_xml::{NsReader, XmlVersion};

use crate::adapters::{Document, Observations};
use crate::contracts::{Finding, Locator, Receipt};

pub(crate) const MAX_PACKAGE: u64 = 16 << 20;
const MAX_PART: u64 = 2 << 20;
const MAX_XML: u64 = 16 << 20;
const MAX_NODES: usize = 4_096;
const MAX_VALUE: usize = 4_096;
const WORD: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const DRAW: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const PRESENTATION: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const SHEET: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";

#[derive(Clone, Copy, Eq, PartialEq)]
enum Lane {
    Word,
    Slide,
    Shared,
    Sheet,
}

pub(crate) fn recognizes_manifest(bytes: &[u8]) -> bool {
    content_type(bytes).is_ok()
}

pub(crate) fn observe_odf(
    bytes: &[u8],
    receipt: &Receipt,
    extension: &str,
) -> crate::store::Result<Document> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(io::Error::other)?;
    if archive.len() > 512
        || archive.has_duplicate_names()
        || archive
            .has_overlapping_entries()
            .map_err(io::Error::other)?
    {
        return Err(invalid("OpenDocument package has invalid or ambiguous entries").into());
    }
    let expected = match extension {
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        _ => return Err(invalid("unsupported OpenDocument format").into()),
    };
    let mut allowance = MAX_XML;
    if read_part(&mut archive, "mimetype", &mut allowance)? != expected.as_bytes() {
        return Err(
            invalid("OpenDocument package MIME marker does not match the source type").into(),
        );
    }
    let part = "content.xml";
    let content = read_part(&mut archive, part, &mut allowance)?;
    let mut document = Document::default();
    let mut retaining = true;
    crate::readers::walk_xml(&content, |_, path, start, end, value| {
        if retaining
            && path
                .get(1)
                .is_some_and(|element| element.rsplit(':').next() == Some("body"))
            && !value.trim().is_empty()
        {
            retaining = document
                .observations
                .push(
                    receipt,
                    value.into(),
                    Locator::PackageXmlText {
                        part: part.into(),
                        path: path.to_vec(),
                        xml_start: start,
                        xml_end: end,
                    },
                )
                .is_some();
        }
        Ok(())
    })?;
    document.observations.pending = true;
    document.observations.findings.push(Finding::new(
        "opendocument_review_required",
        "OpenDocument XML text is available; rendered order and cell coverage have not been certified",
    ).at(Locator::Source));
    Ok(document)
}

struct XmlItem {
    ordinal: u32,
    shape: Option<u32>,
    start: u64,
    end: u64,
    address: String,
    kind: String,
    formula: bool,
    text: String,
}

struct Active {
    depth: usize,
    item: XmlItem,
    capture_depth: Option<usize>,
    suppress: Option<usize>,
    skip: bool,
}

pub(crate) fn document(path: &Path, receipt: &Receipt) -> Document {
    let mut bytes = Vec::new();
    let result =
        File::open(path).and_then(|file| file.take(MAX_PACKAGE + 1).read_to_end(&mut bytes));
    match result {
        Ok(_) => observe(&bytes, receipt),
        Err(error) => {
            let mut observations = Observations {
                pending: true,
                ..Observations::default()
            };
            observations.findings.push(
                Finding::new("office_xml_unavailable", error.to_string()).at(Locator::Source),
            );
            Document {
                observations,
                ..Document::default()
            }
        }
    }
}

pub(crate) fn observe(bytes: &[u8], receipt: &Receipt) -> Document {
    let mut observations = Observations {
        pending: true,
        first_region: Some(Locator::Source),
        ..Observations::default()
    };
    let result = if bytes.len() as u64 > MAX_PACKAGE {
        Err(invalid("Office package exceeds the observation limit"))
    } else {
        read_package(bytes, receipt, &mut observations)
    };
    if let Err(error) = result {
        observations
            .findings
            .push(Finding::new("office_xml_unavailable", error.to_string()).at(Locator::Source));
    }
    let examples: Vec<_> = observations
        .blocks
        .iter()
        .take(8)
        .filter_map(|block| block.cite(0, block.text.len()))
        .collect();
    observations.findings.push(
        Finding::new(
            "office_review_required",
            "Office text is attached with native locators for review",
        )
        .at(Locator::Source)
        .with(examples),
    );
    Document {
        observations,
        ..Document::default()
    }
}

fn read_package(bytes: &[u8], receipt: &Receipt, out: &mut Observations) -> io::Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(io::Error::other)?;
    if archive.len() > 512
        || archive.has_duplicate_names()
        || archive
            .has_overlapping_entries()
            .map_err(io::Error::other)?
    {
        return Err(invalid(
            "Office directory exceeds the entry bounds or has ambiguous ranges",
        ));
    }
    let mut budget = MAX_XML;
    let marker = read_part(&mut archive, "[Content_Types].xml", &mut budget)?;
    let lane = content_type(&marker)?;
    let mut names: Vec<String> = archive
        .file_names()
        .filter_map(std::result::Result::ok)
        .filter(|name| match lane {
            Lane::Word => {
                name == "word/document.xml"
                    || numbered_part(name, "word/header")
                    || numbered_part(name, "word/footer")
            }
            Lane::Slide => numbered_part(name, "ppt/slides/slide"),
            Lane::Sheet => numbered_part(name, "xl/worksheets/sheet"),
            Lane::Shared => false,
        })
        .map(|name| name.into_owned())
        .collect();
    names.sort_unstable();
    if names.is_empty() || names.len() > 128 {
        return Err(invalid(
            "canonical Office parts are missing or exceed the part limit",
        ));
    }
    let shared = if lane == Lane::Sheet
        && archive
            .file_names_raw()
            .any(|name| name == b"xl/sharedStrings.xml")
    {
        let content = read_part(&mut archive, "xl/sharedStrings.xml", &mut budget)?;
        xml_items(&content, Lane::Shared)?
            .into_iter()
            .map(|item| item.text)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    for name in names {
        let content = read_part(&mut archive, &name, &mut budget)?;
        let mut cells = BTreeSet::new();
        for item in xml_items(&content, lane)? {
            let (text, locator) = if lane == Lane::Sheet {
                if !valid_cell_address(&item.address) || !cells.insert(item.address.clone()) {
                    return Err(invalid(
                        "worksheet contains an invalid or repeated cell address",
                    ));
                }
                let text = if item.kind == "s" {
                    let index = item
                        .text
                        .trim()
                        .parse::<usize>()
                        .map_err(io::Error::other)?;
                    shared
                        .get(index)
                        .cloned()
                        .ok_or_else(|| invalid("shared-string index is unavailable"))?
                } else {
                    item.text
                };
                (
                    text,
                    Locator::OfficeCell {
                        part: name.clone(),
                        address: item.address,
                        xml_start: item.start,
                        xml_end: item.end,
                        value_kind: item.kind,
                        cached_formula: item.formula,
                    },
                )
            } else {
                (
                    item.text,
                    Locator::OfficeParagraph {
                        part: name.clone(),
                        paragraph: item.ordinal,
                        shape: item.shape,
                        xml_start: item.start,
                        xml_end: item.end,
                    },
                )
            };
            if !text.trim().is_empty() && out.push(receipt, text, locator).is_none() {
                return Ok(());
            }
        }
    }
    Ok(())
}

fn content_type(bytes: &[u8]) -> io::Result<Lane> {
    const TYPES: &str = "http://schemas.openxmlformats.org/package/2006/content-types";
    let mut input = NsReader::from_reader(bytes);
    let mut kind = None;
    loop {
        let (namespace, event) = input.read_resolved_event().map_err(io::Error::other)?;
        let known =
            matches!(namespace, ResolveResult::Bound(namespace) if namespace.as_ref() == TYPES);
        match event {
            Event::Start(tag) | Event::Empty(tag)
                if known && tag.local_name().as_ref() == "Override" =>
            {
                for attribute in tag.attributes() {
                    let attribute = attribute.map_err(io::Error::other)?;
                    if attribute.key.as_ref() != "ContentType" {
                        continue;
                    }
                    let value = attribute
                        .normalized_value(XmlVersion::Implicit1_0)
                        .map_err(io::Error::other)?;
                    let suffix =
                        value.strip_prefix("application/vnd.openxmlformats-officedocument.");
                    let next = match suffix {
                        Some("wordprocessingml.document.main+xml") => Lane::Word,
                        Some("presentationml.presentation.main+xml") => Lane::Slide,
                        Some("spreadsheetml.sheet.main+xml") => Lane::Sheet,
                        _ => continue,
                    };
                    if kind.replace(next).is_some() {
                        return Err(invalid("Office manifest declares more than one main part"));
                    }
                }
            }
            Event::DocType(_) => return Err(invalid("Office manifest declares a DTD")),
            Event::Eof => {
                return kind
                    .ok_or_else(|| invalid("Office package type is unsupported or encrypted"));
            }
            _ => {}
        }
    }
}

fn numbered_part(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|name| name.strip_suffix(".xml"))
        .is_some_and(|index| {
            !index.is_empty()
                && index.len() <= 8
                && index.bytes().all(|digit| digit.is_ascii_digit())
        })
}

fn read_part<R: Read + io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
    budget: &mut u64,
) -> io::Result<Vec<u8>> {
    let part = archive.by_name(name).map_err(io::Error::other)?;
    let size = part.size();
    if part.encrypted()
        || size > MAX_PART
        || size > *budget
        || (size >= 64 * 1024 && size > part.compressed_size().max(1).saturating_mul(100))
    {
        return Err(invalid(
            "Office XML part exceeds its size or compression allowance",
        ));
    }
    *budget -= size;
    let mut bytes = Vec::new();
    part.take(size + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != size {
        return Err(invalid("Office XML part did not match its declared size"));
    }
    Ok(bytes)
}

fn xml_items(bytes: &[u8], lane: Lane) -> io::Result<Vec<XmlItem>> {
    let mut reader = NsReader::from_reader(bytes);
    reader.config_mut().expand_empty_elements = true;
    let mut results = Vec::new();
    let mut depth = 0;
    let mut ordinal = 0;
    let mut shape = 0;
    let mut shapes = Vec::new();
    let mut active: Option<Active> = None;
    loop {
        let offset = reader.buffer_position();
        let (namespace, event) = reader.read_resolved_event().map_err(io::Error::other)?;
        let namespace = match namespace {
            ResolveResult::Bound(namespace) => namespace.as_ref().to_owned(),
            ResolveResult::Unbound => String::new(),
            ResolveResult::Unknown(_) => return Err(invalid("unknown Office namespace prefix")),
        };
        match event {
            Event::Start(tag) => {
                depth += 1;
                if depth > 96 {
                    return Err(invalid("Office XML depth limit exceeded"));
                }
                let tag_name = tag.local_name();
                let name = tag_name.as_ref();
                if lane == Lane::Slide
                    && namespace == PRESENTATION
                    && matches!(name, "sp" | "pic" | "graphicFrame" | "cxnSp")
                {
                    shape += 1;
                    shapes.push((depth, shape));
                }
                let group = match lane {
                    Lane::Word => namespace == WORD && name == "p",
                    Lane::Slide => namespace == DRAW && name == "p" && !shapes.is_empty(),
                    Lane::Sheet => namespace == SHEET && name == "c",
                    Lane::Shared => namespace == SHEET && name == "si",
                };
                if group {
                    ordinal += 1;
                    if ordinal as usize > MAX_NODES {
                        return Err(invalid("Office group count exceeds the observation limit"));
                    }
                    if let Some(group) = &mut active {
                        group.skip = true;
                        continue;
                    }
                    let (mut address, mut kind) = (String::new(), "n".to_owned());
                    if lane == Lane::Sheet {
                        for attribute in tag.attributes() {
                            let attribute = attribute.map_err(io::Error::other)?;
                            match attribute.key.as_ref() {
                                "r" => {
                                    address = attribute
                                        .normalized_value(XmlVersion::Implicit1_0)
                                        .map_err(io::Error::other)?
                                        .into_owned()
                                }
                                "t" => {
                                    kind = attribute
                                        .normalized_value(XmlVersion::Implicit1_0)
                                        .map_err(io::Error::other)?
                                        .into_owned()
                                }
                                _ => {}
                            }
                        }
                    }
                    active = Some(Active {
                        depth,
                        capture_depth: None,
                        suppress: None,
                        skip: false,
                        item: XmlItem {
                            ordinal,
                            shape: shapes.last().map(|entry| entry.1),
                            start: offset,
                            end: 0,
                            address,
                            kind,
                            formula: false,
                            text: String::new(),
                        },
                    });
                } else if let Some(group) = &mut active {
                    update_group(group, lane, &namespace, name, depth);
                }
            }
            Event::End(_) => {
                if let Some(group) = &mut active {
                    if group.capture_depth == Some(depth) {
                        group.capture_depth = None;
                    }
                    if group.suppress == Some(depth) {
                        group.suppress = None;
                    }
                    if group.depth == depth {
                        let mut group = active.take().expect("active group");
                        group.item.end = reader.buffer_position();
                        if group.skip && lane == Lane::Shared {
                            return Err(invalid("shared-string table is structurally ambiguous"));
                        }
                        if !group.skip {
                            results.push(group.item);
                        }
                    }
                }
                if shapes.last().is_some_and(|shape| shape.0 == depth) {
                    shapes.pop();
                }
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| invalid("unbalanced Office XML"))?;
            }
            Event::Text(text) => {
                if let Some(group) = active
                    .as_mut()
                    .filter(|group| group.capture_depth.is_some() && group.suppress.is_none())
                {
                    append(group, text.as_ref())?;
                }
            }
            Event::GeneralRef(reference) => {
                if let Some(group) = active
                    .as_mut()
                    .filter(|group| group.capture_depth.is_some() && group.suppress.is_none())
                {
                    let character = match reference.as_ref() {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        "apos" => '\'',
                        "quot" => '"',
                        _ => reference
                            .resolve_char_ref()
                            .map_err(io::Error::other)?
                            .ok_or_else(|| invalid("unsupported Office entity"))?,
                    };
                    append(group, character.encode_utf8(&mut [0; 4]))?;
                }
            }
            Event::DocType(_) => return Err(invalid("Office part declares a DTD")),
            Event::Eof => break,
            _ => {}
        }
    }
    if depth != 0 {
        return Err(invalid("Office XML is truncated"));
    }
    Ok(results)
}

fn update_group(group: &mut Active, lane: Lane, namespace: &str, name: &str, depth: usize) {
    if group.suppress.is_some() {
        return;
    }
    match lane {
        Lane::Word if namespace == WORD => match name {
            "del" | "moveFrom" => group.suppress = Some(depth),
            // A hidden run or field can alter the visible value. Leave the
            // paragraph unanalyzed rather than emitting a spurious quote.
            "vanish" | "fldSimple" | "instrText" => group.skip = true,
            "t" => group.capture_depth = Some(depth),
            _ => {}
        },
        Lane::Slide if namespace == DRAW && name == "t" => group.capture_depth = Some(depth),
        Lane::Sheet if namespace == SHEET => match name {
            "f" => group.item.formula = true,
            "v" if group.item.kind != "inlineStr" => group.capture_depth = Some(depth),
            "t" if group.item.kind == "inlineStr" => group.capture_depth = Some(depth),
            "rPh" => group.suppress = Some(depth),
            _ => {}
        },
        Lane::Shared if namespace == SHEET => match name {
            "rPh" => group.suppress = Some(depth),
            "t" => group.capture_depth = Some(depth),
            _ => {}
        },
        _ => {}
    }
}

fn append(group: &mut Active, text: &str) -> io::Result<()> {
    if group.item.text.len() + text.len() > MAX_VALUE {
        return Err(invalid("Office text exceeds the per-block limit"));
    }
    group.item.text.push_str(text);
    Ok(())
}

fn valid_cell_address(address: &str) -> bool {
    let letters = address.bytes().take_while(u8::is_ascii_uppercase).count();
    if !(1..=3).contains(&letters) || address.len() > 10 {
        return false;
    }
    let column = address[..letters]
        .bytes()
        .fold(0_u32, |n, letter| n * 26 + u32::from(letter - b'A' + 1));
    let row = &address[letters..];
    column <= 16_384
        && !row.starts_with('0')
        && row.bytes().all(|digit| digit.is_ascii_digit())
        && row
            .parse::<u32>()
            .is_ok_and(|row| (1..=1_048_576).contains(&row))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
