//! Bounded native ISO-BMFF item locations and derived-image relationships.
//! File/idat extents are copied from owned input only; no external resolution.
use crate::{
    Failure, Result,
    avif::{be32, boxes},
    avif_auxiliary::{ItemProperties, is_alpha_property},
};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

struct Reader<'a> {
    bytes: &'a [u8],
    cursor: usize,
}
impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, cursor: 0 }
    }
    fn number(&mut self, length: usize) -> Result<u64> {
        if length > 8 {
            return Err(Failure("INVALID_IMAGE"));
        }
        let end = self
            .cursor
            .checked_add(length)
            .ok_or(Failure("INVALID_IMAGE"))?;
        let value = self
            .bytes
            .get(self.cursor..end)
            .ok_or(Failure("INVALID_IMAGE"))?
            .iter()
            .fold(0u64, |n, byte| (n << 8) | u64::from(*byte));
        self.cursor = end;
        Ok(value)
    }
    fn finished(&self) -> bool {
        self.cursor == self.bytes.len()
    }
}
struct Location {
    method: u16,
    extents: Vec<(u64, u64)>,
}
pub(super) struct Items<'a> {
    file: &'a [u8],
    idat: Option<&'a [u8]>,
    pub(super) primary: u32,
    kinds: BTreeMap<u32, [u8; 4]>,
    locations: BTreeMap<u32, Location>,
    references: BTreeMap<(u32, [u8; 4]), Vec<u32>>,
    reference_count: usize,
}
impl<'a> Items<'a> {
    pub(super) fn parse(file: &'a [u8]) -> Result<Self> {
        let top = boxes(file)?;
        let ftyp = top
            .iter()
            .find(|(kind, _)| kind == b"ftyp")
            .map(|(_, v)| *v)
            .ok_or(Failure("INVALID_IMAGE"))?;
        if ftyp.len() < 8
            || ftyp.len() % 4 != 0
            || !ftyp
                .chunks_exact(4)
                .enumerate()
                .any(|(index, brand)| index != 1 && brand == b"avif")
        {
            return Err(Failure("INVALID_IMAGE"));
        }
        let meta = top
            .iter()
            .find(|(kind, _)| kind == b"meta")
            .map(|(_, v)| *v)
            .ok_or(Failure("INVALID_IMAGE"))?;
        if meta.len() < 4 || meta[0] != 0 {
            return Err(Failure("INVALID_IMAGE"));
        }
        let children = boxes(&meta[4..])?;
        let mut result = Self {
            file,
            idat: None,
            primary: 0,
            kinds: BTreeMap::new(),
            locations: BTreeMap::new(),
            references: BTreeMap::new(),
            reference_count: 0,
        };
        for (kind, value) in children {
            match &kind {
                b"pitm" => {
                    if result.primary != 0 || value.len() < 6 || value[0] > 1 {
                        return Err(Failure("INVALID_IMAGE"));
                    }
                    result.primary = if value[0] == 0 {
                        u32::from(u16::from_be_bytes(value[4..6].try_into().unwrap()))
                    } else {
                        be32(value.get(4..).ok_or(Failure("INVALID_IMAGE"))?)?
                    };
                }
                b"idat" => {
                    if result.idat.replace(value).is_some() {
                        return Err(Failure("INVALID_IMAGE"));
                    }
                }
                b"iinf" => result.item_info(value)?,
                b"iloc" => result.item_locations(value)?,
                b"iref" => result.item_references(value)?,
                _ => {}
            }
        }
        if result.primary == 0 || !result.kinds.contains_key(&result.primary) {
            return Err(Failure("INVALID_IMAGE"));
        }
        Ok(result)
    }
    fn item_info(&mut self, value: &[u8]) -> Result<()> {
        if value.len() < 6 {
            return Err(Failure("INVALID_IMAGE"));
        }
        let (count, start) = if value[0] == 0 {
            (
                usize::from(u16::from_be_bytes(value[4..6].try_into().unwrap())),
                6,
            )
        } else {
            (
                usize::try_from(be32(value.get(4..).ok_or(Failure("INVALID_IMAGE"))?)?)
                    .map_err(|_| Failure("IMAGE_TOO_LARGE"))?,
                8,
            )
        };
        if count > 4096 {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
        let entries = boxes(value.get(start..).ok_or(Failure("INVALID_IMAGE"))?)?;
        if entries.len() != count {
            return Err(Failure("INVALID_IMAGE"));
        }
        for (kind, entry) in entries {
            if kind != *b"infe" || entry.len() < 12 {
                return Err(Failure("INVALID_IMAGE"));
            }
            let (id, protection, type_start) = match entry[0] {
                2 => (
                    u32::from(u16::from_be_bytes(entry[4..6].try_into().unwrap())),
                    u16::from_be_bytes(entry[6..8].try_into().unwrap()),
                    8,
                ),
                3 if entry.len() >= 14 => (
                    be32(&entry[4..])?,
                    u16::from_be_bytes(entry[8..10].try_into().unwrap()),
                    10,
                ),
                _ => return Err(Failure("NATIVE_AVIF_ITEM_VERSION_PENDING")),
            };
            if protection != 0 {
                return Err(Failure("NATIVE_AVIF_ENCRYPTED_ITEM_PENDING"));
            }
            if id == 0
                || self
                    .kinds
                    .insert(id, entry[type_start..type_start + 4].try_into().unwrap())
                    .is_some()
            {
                return Err(Failure("INVALID_IMAGE"));
            }
            if self.kinds.len() > 4096 {
                return Err(Failure("IMAGE_TOO_LARGE"));
            }
        }
        Ok(())
    }
    fn item_locations(&mut self, value: &[u8]) -> Result<()> {
        if value.len() < 8 || value[0] > 2 {
            return Err(Failure("INVALID_IMAGE"));
        }
        let version = value[0];
        let mut reader = Reader::new(&value[4..]);
        let sizes = reader.number(1)? as u8;
        let secondary = reader.number(1)? as u8;
        let offset = usize::from(sizes >> 4);
        let length = usize::from(sizes & 15);
        let base_size = usize::from(secondary >> 4);
        let index_size = if version == 0 {
            0
        } else {
            usize::from(secondary & 15)
        };
        if [offset, length, base_size, index_size]
            .iter()
            .any(|n| *n > 8)
        {
            return Err(Failure("INVALID_IMAGE"));
        }
        let count = reader.number(if version == 2 { 4 } else { 2 })?;
        if count > 4096 {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
        let mut total = 0usize;
        for _ in 0..count {
            let id = reader.number(if version == 2 { 4 } else { 2 })? as u32;
            let method = if version == 0 {
                0
            } else {
                (reader.number(2)? & 15) as u16
            };
            if method > 1 {
                return Err(Failure("NATIVE_AVIF_ITEM_OFFSET_PENDING"));
            }
            if reader.number(2)? != 0 {
                return Err(Failure("INVALID_IMAGE"));
            }
            let base = reader.number(base_size)?;
            let count = reader.number(2)?;
            if count == 0 || count > 4096 {
                return Err(Failure("INVALID_IMAGE"));
            }
            let mut extents = Vec::new();
            for _ in 0..count {
                total += 1;
                if total > 65536 {
                    return Err(Failure("IMAGE_TOO_LARGE"));
                }
                reader.number(index_size)?;
                let start = base
                    .checked_add(reader.number(offset)?)
                    .ok_or(Failure("INVALID_IMAGE"))?;
                let size = reader.number(length)?;
                extents.push((start, size));
            }
            if id == 0
                || self
                    .locations
                    .insert(id, Location { method, extents })
                    .is_some()
            {
                return Err(Failure("INVALID_IMAGE"));
            }
            if self.locations.len() > 4096 {
                return Err(Failure("IMAGE_TOO_LARGE"));
            }
        }
        if !reader.finished() {
            return Err(Failure("INVALID_IMAGE"));
        }
        Ok(())
    }
    fn item_references(&mut self, value: &[u8]) -> Result<()> {
        if value.len() < 4 || value[0] > 1 {
            return Err(Failure("INVALID_IMAGE"));
        }
        let width = if value[0] == 0 { 2 } else { 4 };
        for (kind, data) in boxes(&value[4..])? {
            let mut reader = Reader::new(data);
            let from = reader.number(width)? as u32;
            let count = reader.number(2)?;
            if count == 0 || count > 4096 {
                return Err(Failure("INVALID_IMAGE"));
            }
            if self.references.contains_key(&(from, kind)) {
                return Err(Failure("INVALID_IMAGE"));
            }
            self.reference_count += count as usize;
            if self.reference_count > 65536 {
                return Err(Failure("IMAGE_TOO_LARGE"));
            }
            let mut targets = Vec::new();
            for _ in 0..count {
                let to = reader.number(width)? as u32;
                if to == 0 || to == from {
                    return Err(Failure("INVALID_IMAGE"));
                }
                targets.push(to);
            }
            if !reader.finished() {
                return Err(Failure("INVALID_IMAGE"));
            }
            self.references.insert((from, kind), targets);
            if self.references.len() > 4096 {
                return Err(Failure("IMAGE_TOO_LARGE"));
            }
        }
        Ok(())
    }
    pub(super) fn kind(&self, id: u32) -> Result<[u8; 4]> {
        self.kinds.get(&id).copied().ok_or(Failure("INVALID_IMAGE"))
    }
    pub(super) fn references(&self, id: u32, kind: [u8; 4]) -> &[u32] {
        self.references
            .get(&(id, kind))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
    pub(super) fn auxiliary_sources(&self, target: u32) -> impl Iterator<Item = u32> + '_ {
        self.references
            .iter()
            .filter_map(move |((from, kind), targets)| {
                if kind == b"auxl" && targets.contains(&target) {
                    Some(*from)
                } else {
                    None
                }
            })
    }
    pub(super) fn alpha_source(
        &self,
        target: u32,
        properties: &ItemProperties<'_>,
    ) -> Result<Option<u32>> {
        let mut selected = None;
        // The installed original walks its image map in ascending item-ID
        // order and set_alpha_channel replaces any previous auxiliary image.
        // BTreeMap iteration preserves that order; the last matching item wins.
        for source in self.auxiliary_sources(target) {
            self.kind(source)?;
            let (_, value) = properties
                .get(&source)
                .and_then(|values| values.iter().find(|(kind, _)| kind == b"auxC"))
                .ok_or(Failure("INVALID_IMAGE"))?;
            if is_alpha_property(value)? {
                selected = Some(source);
            }
        }
        Ok(selected)
    }
    pub(super) fn decode_graph(&self, properties: &ItemProperties<'_>) -> Result<()> {
        fn visit(
            items: &Items<'_>,
            properties: &ItemProperties<'_>,
            id: u32,
            active: &mut BTreeSet<u32>,
            seen: &mut BTreeSet<u32>,
        ) -> Result<()> {
            if active.contains(&id) {
                return Err(Failure("INVALID_IMAGE"));
            }
            if seen.contains(&id) {
                return Ok(());
            }
            if active.len() >= 32 || seen.len() >= 4096 {
                return Err(Failure("IMAGE_TOO_LARGE"));
            }
            items.kind(id)?;
            active.insert(id);
            for child in items.references(id, *b"dimg") {
                visit(items, properties, *child, active, seen)?;
            }
            if let Some(alpha) = items.alpha_source(id, properties)? {
                visit(items, properties, alpha, active, seen)?;
            }
            active.remove(&id);
            seen.insert(id);
            Ok(())
        }
        visit(
            self,
            properties,
            self.primary,
            &mut BTreeSet::new(),
            &mut BTreeSet::new(),
        )
    }
    pub(super) fn data(&self, id: u32) -> Result<Cow<'a, [u8]>> {
        let location = self.locations.get(&id).ok_or(Failure("INVALID_IMAGE"))?;
        let source = if location.method == 0 {
            self.file
        } else {
            self.idat.ok_or(Failure("INVALID_IMAGE"))?
        };
        let mut parts = Vec::new();
        let mut total = 0usize;
        for &(offset, length) in &location.extents {
            let start = usize::try_from(offset).map_err(|_| Failure("INVALID_IMAGE"))?;
            let end = if length == 0 {
                source.len()
            } else {
                start
                    .checked_add(usize::try_from(length).map_err(|_| Failure("INVALID_IMAGE"))?)
                    .ok_or(Failure("INVALID_IMAGE"))?
            };
            let part = source.get(start..end).ok_or(Failure("INVALID_IMAGE"))?;
            total = total
                .checked_add(part.len())
                .filter(|n| *n as u64 <= crate::MAX_INPUT)
                .ok_or(Failure("IMAGE_TOO_LARGE"))?;
            parts.push(part);
        }
        if parts.len() == 1 {
            return Ok(Cow::Borrowed(parts[0]));
        }
        let mut output = Vec::new();
        output
            .try_reserve_exact(total)
            .map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
        for part in parts {
            output.extend_from_slice(part);
        }
        Ok(Cow::Owned(output))
    }
}
