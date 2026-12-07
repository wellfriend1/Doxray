//! Streaming XML for Office parts. A part is read event by event straight
//! from its ZIP entry ([`crate::safezip::SafeZip::reader`]), so neither the
//! part's text nor a tree of it is ever held: memory is the read buffer, the
//! open elements and what the reader keeps.
//!
//! The walk is as strict as the DOM parser it replaced (roxmltree) where
//! that decides whether a part is read at all: a DTD, an undefined entity,
//! an unbound prefix, a duplicated attribute, a character XML does not
//! allow, a mismatched or missing end tag, a second root or text outside it
//! make the part unreadable, and a reader treats an unreadable part as
//! before (no text from it). Line ends are normalized and references
//! resolved as XML says, so text reads the same as through the DOM.

use std::borrow::Cow;
use std::io::BufRead;

use quick_xml::NsReader;
use quick_xml::XmlVersion;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{NamespaceResolver, ResolveResult};

/// Open elements deeper than this make a part unreadable. Office parts nest
/// a few dozen levels (tables in tables included); without a bound, a part
/// of nothing but opening tags would cost memory per level.
pub const MAX_DEPTH: usize = 4096;

/// A part that is not well-formed XML (or could not be read): it gives no
/// text, as a part the DOM parser refused gave none.
#[derive(Debug)]
pub struct Unreadable;

pub type XmlResult<T> = Result<T, Unreadable>;

impl From<quick_xml::Error> for Unreadable {
    fn from(_: quick_xml::Error) -> Self {
        Unreadable
    }
}

impl From<quick_xml::events::attributes::AttrError> for Unreadable {
    fn from(_: quick_xml::events::attributes::AttrError) -> Self {
        Unreadable
    }
}

/// A character XML 1.0 allows in a document.
fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..)
}

fn xml_text(s: &str) -> XmlResult<()> {
    // Only control characters and U+FFFE/U+FFFF can fail; skip the scan for
    // the common case of plain text.
    if s.bytes().all(|b| b >= 0x20 && b != 0xEF) {
        return Ok(());
    }
    if s.chars().all(xml_char) {
        Ok(())
    } else {
        Err(Unreadable)
    }
}

/// An element that just opened.
pub struct Tag<'a> {
    /// Its namespace, when bound.
    pub namespace: Option<&'a str>,
    start: BytesStart<'a>,
    resolver: &'a NamespaceResolver,
}

impl<'a> Tag<'a> {
    /// Its name without the prefix.
    pub fn local(&self) -> &str {
        self.start.local_name().into_inner()
    }

    /// The value of the first attribute with this local name, whatever its
    /// namespace (namespace declarations are not attributes).
    pub fn attr(&self, local: &str) -> XmlResult<Option<Cow<'_, str>>> {
        self.find(local, false)
    }

    /// The value of the first attribute with this local name that has a
    /// namespace (a prefixed one, as `r:id`).
    pub fn attr_ns(&self, local: &str) -> XmlResult<Option<Cow<'_, str>>> {
        self.find(local, true)
    }

    fn find(&self, local: &str, namespaced: bool) -> XmlResult<Option<Cow<'_, str>>> {
        for a in self.start.attributes() {
            let a = a?;
            let key = a.key.into_inner();
            if is_namespace_declaration(key) {
                continue;
            }
            // Every prefix is bound (checked when the element opened), so a
            // prefixed attribute has a namespace and an unprefixed one none.
            let (prefixed, name) = match key.split_once(':') {
                Some((_, name)) => (true, name),
                None => (false, key),
            };
            if name != local || (namespaced && !prefixed) {
                continue;
            }
            if !a.value.contains(['&', '\t', '\n', '\r']) {
                return Ok(Some(a.value));
            }
            return Ok(Some(a.normalized_value(XmlVersion::Implicit1_0)?));
        }
        Ok(None)
    }

    /// Every attribute parses, has a bound prefix, resolves its references
    /// and holds only XML characters.
    fn check(&self) -> XmlResult<()> {
        for a in self.start.attributes() {
            let a = a?;
            let key = a.key.into_inner();
            if is_namespace_declaration(key) {
                continue;
            }
            // An unprefixed attribute has no namespace to look up.
            if key.contains(':')
                && let (ResolveResult::Unknown(_), _) = self.resolver.resolve_attribute(a.key)
            {
                return Err(Unreadable);
            }
            // A value without references or characters to check is fine as
            // it is (the common case); only the rest is resolved.
            if a.value.bytes().all(|b| b >= 0x20 && b != b'&' && b != 0xEF) {
                continue;
            }
            xml_text(&a.normalized_value(XmlVersion::Implicit1_0)?)?;
        }
        Ok(())
    }
}

fn is_namespace_declaration(key: &str) -> bool {
    key == "xmlns" || key.starts_with("xmlns:")
}

/// One step of a walk through a part, in document order.
pub enum Step<'a> {
    /// An element opens (an empty element opens and then closes).
    Open(Tag<'a>),
    /// The innermost open element closes.
    Close,
    /// Character data: text, a CDATA section or a reference, resolved, line
    /// ends normalized. Consecutive pieces belong to one text node.
    Text(Cow<'a, str>),
    /// A comment or processing instruction (it ends a text node).
    Other,
    /// The end of the part; the document was well-formed.
    End,
}

/// A pull reader over one part.
pub struct Pull<R: BufRead> {
    reader: NsReader<R>,
    buf: Vec<u8>,
    depth: usize,
    roots: usize,
    seen_any: bool,
}

impl<R: BufRead> Pull<R> {
    pub fn new(source: R) -> Self {
        let mut reader = NsReader::from_reader(source);
        let config = reader.config_mut();
        config.expand_empty_elements = true;
        config.check_end_names = true;
        config.check_comments = true;
        config.trim_text(false);
        Pull {
            reader,
            buf: Vec::with_capacity(64 * 1024),
            depth: 0,
            roots: 0,
            seen_any: false,
        }
    }

    /// The next step, or [`Unreadable`] as soon as the part is known not to
    /// be well-formed.
    pub fn next(&mut self) -> XmlResult<Step<'_>> {
        self.buf.clear();
        let first = !self.seen_any;
        self.seen_any = true;
        let event = self.reader.read_event_into(&mut self.buf)?;
        let resolver = self.reader.resolver();
        Ok(match event {
            Event::Start(start) => {
                if self.depth == 0 {
                    self.roots += 1;
                    if self.roots > 1 {
                        return Err(Unreadable);
                    }
                }
                if self.depth >= MAX_DEPTH {
                    return Err(Unreadable);
                }
                let (ns, _) = resolver.resolve_element(start.name());
                let namespace = match ns {
                    ResolveResult::Bound(n) => Some(n.into_inner()),
                    ResolveResult::Unbound => None,
                    ResolveResult::Unknown(_) => return Err(Unreadable),
                };
                let tag = Tag {
                    namespace,
                    start,
                    resolver,
                };
                tag.check()?;
                self.depth += 1;
                Step::Open(tag)
            }
            Event::End(_) => {
                self.depth = self.depth.checked_sub(1).ok_or(Unreadable)?;
                Step::Close
            }
            Event::Empty(_) => return Err(Unreadable),
            Event::Text(t) => {
                let text = t.xml10_content();
                xml_text(&text)?;
                if self.depth == 0 {
                    if !text.chars().all(|c| matches!(c, ' ' | '\t' | '\n' | '\r')) {
                        return Err(Unreadable);
                    }
                    Step::Other
                } else {
                    Step::Text(text)
                }
            }
            Event::CData(c) => {
                if self.depth == 0 {
                    return Err(Unreadable);
                }
                let text = c.xml10_content();
                xml_text(&text)?;
                Step::Text(text)
            }
            Event::GeneralRef(r) => {
                if self.depth == 0 {
                    return Err(Unreadable);
                }
                let text = match r.resolve_char_ref() {
                    Ok(Some(c)) if xml_char(c) => Cow::Owned(c.to_string()),
                    Ok(Some(_)) | Err(_) => return Err(Unreadable),
                    Ok(None) => Cow::Borrowed(resolve_predefined_entity(&r).ok_or(Unreadable)?),
                };
                Step::Text(text)
            }
            Event::Comment(c) => {
                xml_text(&c)?;
                Step::Other
            }
            Event::PI(_) => Step::Other,
            // The declaration only as the very first thing; no DTD at all
            // (no entity can expand).
            Event::Decl(_) if first => Step::Other,
            Event::Decl(_) | Event::DocType(_) => return Err(Unreadable),
            Event::Eof => {
                if self.depth != 0 || self.roots != 1 {
                    return Err(Unreadable);
                }
                Step::End
            }
        })
    }
}
