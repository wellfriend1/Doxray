//! Scratch-backed cross-reference index for the seekable large-file lane.
//! Entries are merged in revision order; the newest definition of an ID wins.

use std::cmp::Ordering;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::sync::Mutex;

use super::{XrefEntry, MAX_DOCUMENT_OBJECTS};
use crate::error::{Result, WellfriendError};
use crate::fast_hash::ObjectMap;

type Id = (u32, u16);
type Record = (Id, XrefEntry);
const RECORD_BYTES: u64 = 20;

pub(super) struct Builder {
    entries: File,
    count: usize,
}

impl Builder {
    pub(super) fn open() -> Result<Self> {
        Ok(Self {
            entries: tempfile::tempfile()?,
            count: 0,
        })
    }

    pub(super) fn append(&mut self, section: ObjectMap<XrefEntry>) -> Result<()> {
        let mut new: Vec<_> = section.into_iter().collect();
        new.sort_unstable_by_key(|record| record.0);
        let mut new = new.into_iter().peekable();
        self.entries.rewind()?;
        let mut older = BufReader::new(&mut self.entries);
        let mut remaining = self.count;
        let mut current = next(&mut older, &mut remaining)?;
        let mut file = tempfile::tempfile()?;
        let mut output = BufWriter::new(&mut file);
        let mut count = 0;
        let mut free_head = false;
        while current.is_some() || new.peek().is_some() {
            let take_current = match (&current, new.peek()) {
                (Some(old), Some(candidate)) => match old.0.cmp(&candidate.0) {
                    Ordering::Equal => {
                        new.next();
                        true
                    }
                    Ordering::Less => true,
                    Ordering::Greater => false,
                },
                (Some(_), None) => true,
                (None, _) => false,
            };
            let record = if take_current {
                let record = current.take().expect("existing xref record");
                current = next(&mut older, &mut remaining)?;
                record
            } else {
                new.next().expect("section xref record")
            };
            free_head |= record.0 == (0, u16::MAX) && matches!(record.1, XrefEntry::Free);
            count += 1;
            if count > MAX_DOCUMENT_OBJECTS + usize::from(free_head) {
                return Err(WellfriendError::ResourceLimit(
                    "xref index contains too many definitions".into(),
                ));
            }
            write_record(&mut output, record)?;
        }
        output.flush()?;
        drop(output);
        self.entries = file;
        self.count = count;
        Ok(())
    }

    pub(super) fn finish(mut self, startxref: usize) -> Result<Index> {
        self.entries.rewind()?;
        let mut read = BufReader::new(&mut self.entries);
        let mut ids = Vec::new();
        let mut offsets = vec![startxref];
        let mut compressed = false;
        for _ in 0..self.count {
            let (key, value) = read_record(&mut read)?;
            match value {
                XrefEntry::Free => continue,
                XrefEntry::Uncompressed { offset } => offsets.push(offset),
                XrefEntry::Compressed { .. } => compressed = true,
            }
            ids.push(key);
        }
        offsets.sort_unstable();
        offsets.dedup();
        let mut boundary_file = tempfile::tempfile()?;
        let mut writer = BufWriter::new(&mut boundary_file);
        for &offset in &offsets {
            writer.write_all(&(offset as u64).to_le_bytes())?;
        }
        writer.flush()?;
        drop(writer);
        Ok(Index {
            entries: Mutex::new(self.entries),
            count: self.count,
            boundaries: Mutex::new(boundary_file),
            boundary_count: offsets.len(),
            live_ids: ids.into_boxed_slice(),
            compressed,
        })
    }
}

pub(super) struct Index {
    entries: Mutex<File>,
    pub(super) count: usize,
    boundaries: Mutex<File>,
    boundary_count: usize,
    pub(super) live_ids: Box<[Id]>,
    pub(super) compressed: bool,
}

impl Index {
    pub(super) fn get(&self, id: Id) -> Result<Option<XrefEntry>> {
        let mut file = self
            .entries
            .lock()
            .map_err(|_| WellfriendError::invalid_input("xref scratch lock is unavailable"))?;
        let (mut low, mut high) = (0, self.count);
        while low < high {
            let mid = low + (high - low) / 2;
            file.seek(SeekFrom::Start(mid as u64 * RECORD_BYTES))?;
            let (candidate, entry) = read_record(&mut *file)?;
            match candidate.cmp(&id) {
                Ordering::Equal => return Ok(Some(entry)),
                Ordering::Less => low = mid + 1,
                Ordering::Greater => high = mid,
            }
        }
        Ok(None)
    }

    pub(super) fn boundary(&self, offset: usize) -> Result<Option<usize>> {
        let mut file = self
            .boundaries
            .lock()
            .map_err(|_| WellfriendError::invalid_input("xref boundary lock is unavailable"))?;
        let (mut low, mut high) = (0, self.boundary_count);
        let mut bytes = [0; 8];
        while low < high {
            let mid = low + (high - low) / 2;
            file.seek(SeekFrom::Start(mid as u64 * 8))?;
            file.read_exact(&mut bytes)?;
            if u64::from_le_bytes(bytes) <= offset as u64 {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        if low == self.boundary_count {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(low as u64 * 8))?;
        file.read_exact(&mut bytes)?;
        Ok(Some(
            usize::try_from(u64::from_le_bytes(bytes)).map_err(|_| invalid_record())?,
        ))
    }
}

fn next(read: &mut impl Read, remaining: &mut usize) -> Result<Option<Record>> {
    if *remaining == 0 {
        return Ok(None);
    }
    *remaining -= 1;
    read_record(read).map(Some)
}

fn write_record(write: &mut impl Write, ((number, generation), entry): Record) -> Result<()> {
    let (kind, first, second) = match entry {
        XrefEntry::Free => (0, 0, 0),
        XrefEntry::Uncompressed { offset } => (1, offset as u64, 0),
        XrefEntry::Compressed { stream_obj, index } => (2, u64::from(stream_obj), index),
    };
    let mut data = [0; RECORD_BYTES as usize];
    data[..4].copy_from_slice(&number.to_le_bytes());
    data[4..6].copy_from_slice(&generation.to_le_bytes());
    data[6] = kind;
    data[8..16].copy_from_slice(&first.to_le_bytes());
    data[16..20].copy_from_slice(&second.to_le_bytes());
    write.write_all(&data)?;
    Ok(())
}

fn read_record(read: &mut impl Read) -> Result<Record> {
    let mut data = [0; RECORD_BYTES as usize];
    read.read_exact(&mut data)?;
    let number = u32::from_le_bytes(data[..4].try_into().expect("record number"));
    let generation = u16::from_le_bytes(data[4..6].try_into().expect("record generation"));
    let first = u64::from_le_bytes(data[8..16].try_into().expect("record payload"));
    let entry = match data[6] {
        0 => XrefEntry::Free,
        1 => XrefEntry::Uncompressed {
            offset: usize::try_from(first).map_err(|_| invalid_record())?,
        },
        2 => XrefEntry::Compressed {
            stream_obj: u32::try_from(first).map_err(|_| invalid_record())?,
            index: u32::from_le_bytes(data[16..20].try_into().expect("record member index")),
        },
        _ => return Err(invalid_record()),
    };
    Ok(((number, generation), entry))
}

fn invalid_record() -> WellfriendError {
    WellfriendError::MalformedPdf("invalid scratch-backed xref record".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_index_keeps_newest_definitions_and_sorted_boundaries() {
        let mut builder = Builder::open().unwrap();
        builder
            .append(
                [
                    ((0, u16::MAX), XrefEntry::Free),
                    ((3, 0), XrefEntry::Uncompressed { offset: 72 }),
                    (
                        (4, 0),
                        XrefEntry::Compressed {
                            stream_obj: 3,
                            index: 1,
                        },
                    ),
                ]
                .into_iter()
                .collect(),
            )
            .unwrap();
        builder
            .append(
                [
                    ((2, 0), XrefEntry::Uncompressed { offset: 13 }),
                    ((3, 0), XrefEntry::Uncompressed { offset: 20 }),
                ]
                .into_iter()
                .collect(),
            )
            .unwrap();
        let index = builder.finish(95).unwrap();
        assert_eq!(
            index.get((3, 0)).unwrap(),
            Some(XrefEntry::Uncompressed { offset: 72 })
        );
        assert_eq!(index.get((3, 1)).unwrap(), None);
        assert_eq!(
            index.get((4, 0)).unwrap(),
            Some(XrefEntry::Compressed {
                stream_obj: 3,
                index: 1
            })
        );
        assert_eq!(index.boundary(13).unwrap(), Some(72));
        assert_eq!(index.boundary(72).unwrap(), Some(95));
        assert_eq!(index.boundary(95).unwrap(), None);
        assert_eq!(index.live_ids.as_ref(), &[(2, 0), (3, 0), (4, 0)]);
    }
}
