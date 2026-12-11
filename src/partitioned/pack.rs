//! Immutable namespace-local input pack. Workers unpack only the bounded
//! shard they claimed, never a batch's corpus.

use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom};

use super::*;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    sha256: String,
    offset: u64,
    bytes: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Index {
    version: u32,
    artifact: Artifact,
    objects: Vec<Entry>,
}

const INDEX: &str = "object-pack.json";
const DATA: &str = "object-pack.bin";

pub(super) fn exists(workspace: &Workspace) -> Result<bool> {
    Ok(workspace.root().join(INDEX).try_exists()?)
}

/// Called only in the private replica staging directory after the unpacked
/// snapshot has passed its complete workspace integrity check.
pub(super) fn create(workspace: &Workspace) -> Result<()> {
    let root = workspace.root();
    let receipts = workspace.receipts()?;
    let objects = objects(&receipts)?;
    let mut pack = BufWriter::new(
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(root.join(DATA))?,
    );
    let mut offset = 0;
    let mut index = Vec::with_capacity(objects.len());
    for (&hash, &size) in &objects {
        let original = File::open(root.join("objects").join(hash))?;
        let copied = io::copy(&mut original.take(size + 1), &mut pack)?;
        if copied != size {
            return Err(invalid("staged object length differs from its admission"));
        }
        index.push(Entry {
            sha256: hash.into(),
            offset,
            bytes: size,
        });
        offset += size;
    }
    pack.flush()?;
    pack.get_ref().sync_all()?;
    let (sha256, bytes) = hash_stream(File::open(root.join(DATA))?)?;
    if bytes != offset {
        return Err(invalid("pack size differs from its census"));
    }
    write_json_new(
        &root.join(INDEX),
        &Index {
            version: 1,
            artifact: Artifact {
                name: DATA.into(),
                sha256,
                bytes,
            },
            objects: index,
        },
    )?;
    verify(workspace)?;
    for hash in objects.keys() {
        fs::remove_file(root.join("objects").join(hash))?;
    }
    sync_directory(&root.join("objects"))?;
    sync_directory(root)?;
    Ok(())
}

fn index(workspace: &Workspace) -> Result<(Index, usize)> {
    let path = workspace.root().join(INDEX);
    if fs::metadata(&path)?.len() > 128 << 10 {
        return Err(invalid("pack index exceeds its metadata budget"));
    }
    let index: Index = read_json(&path)?;
    let receipts = workspace.receipts()?;
    let expected = objects(&receipts)?;
    let mut offset = 0_u64;
    if index.version != 1 || index.artifact.name != DATA || index.objects.len() != expected.len() {
        return Err(invalid("pack index identity differs from its admissions"));
    }
    for (entry, (hash, size)) in index.objects.iter().zip(expected) {
        if entry.sha256 != hash || entry.bytes != size || entry.offset != offset {
            return Err(invalid("pack range does not match its immutable object"));
        }
        offset = offset
            .checked_add(size)
            .ok_or_else(|| invalid("pack extent overflow"))?;
    }
    if offset != index.artifact.bytes || offset > crate::store::MAX_WORKSPACE_BYTES {
        return Err(invalid("pack length differs from its manifest"));
    }
    Ok((index, receipts.len()))
}

pub(super) fn verify(workspace: &Workspace) -> Result<usize> {
    let (index, receipts) = index(workspace)?;
    let path = workspace.root().join(DATA);
    crate::store::verify_file(&path, &index.artifact.sha256, index.artifact.bytes)?;
    let mut pack = BufReader::new(File::open(path)?);
    for entry in index.objects {
        crate::store::verify_reader(
            (&mut pack).take(entry.bytes),
            &entry.sha256,
            entry.bytes,
            DATA,
        )?;
    }
    Ok(receipts)
}

pub(super) fn open_verified_object(
    workspace: &Workspace,
    source: &crate::contracts::SourceVersion,
) -> Result<(File, u64)> {
    let (index, _) = index(workspace)?;
    let entry = index
        .objects
        .iter()
        .find(|entry| entry.sha256 == source.sha256 && entry.bytes == source.bytes)
        .ok_or_else(|| invalid("source is absent from its verified object pack"))?;
    let mut pack = File::open(workspace.root().join(DATA))?;
    if pack.metadata()?.len() != index.artifact.bytes {
        return Err(invalid("packed bytes are incomplete"));
    }
    pack.seek(SeekFrom::Start(entry.offset))?;
    crate::store::verify_reader(
        (&mut pack).take(entry.bytes),
        &entry.sha256,
        entry.bytes,
        DATA,
    )?;
    Ok((pack, entry.offset))
}

pub(super) fn restore(source: &Workspace, destination: &Path) -> Result<Workspace> {
    let (index, expected) = index(source)?;
    fs::create_dir(destination)?;
    let result = Workspace::open(destination)?;
    for item in ["manifest.json", "snapshot.json", "provider-disabled.json"] {
        crate::store::copy_immutable(&source.root().join(item), &result.root().join(item))?;
    }
    for admission in fs::read_dir(source.root().join("admissions"))? {
        let admission = admission?;
        if !admission.file_type()?.is_file() {
            return Err(invalid("pack contains a non-file admission record"));
        }
        crate::store::copy_immutable(
            &admission.path(),
            &result.root().join("admissions").join(admission.file_name()),
        )?;
    }
    let mut pack = File::open(source.root().join(DATA))?;
    if pack.metadata()?.len() != index.artifact.bytes {
        return Err(invalid("packed bytes are incomplete"));
    }
    for object in index.objects {
        pack.seek(SeekFrom::Start(object.offset))?;
        let path = result.root().join("objects").join(&object.sha256);
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)?;
        io::copy(&mut (&mut pack).take(object.bytes), &mut output)?;
        output.sync_all()?;
    }
    let (count, revision) = result.verify_integrity()?;
    if count != expected || revision != 0 {
        return Err(invalid("hydrated pack does not match its sealed input"));
    }
    Ok(result)
}

fn objects(receipts: &[Receipt]) -> Result<std::collections::BTreeMap<&str, u64>> {
    let mut objects = std::collections::BTreeMap::new();
    for source in receipts
        .iter()
        .filter_map(|receipt| receipt.source.as_ref())
    {
        let hash = source.sha256.as_str();
        if hash.len() != 64
            || !hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || objects
                .insert(hash, source.bytes)
                .is_some_and(|prior| prior != source.bytes)
        {
            return Err(invalid(
                "invalid object digest or length in the packed admissions",
            ));
        }
    }
    Ok(objects)
}
