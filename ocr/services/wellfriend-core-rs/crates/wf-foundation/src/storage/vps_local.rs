//! Port of `src/backend/integrations/storage/vps-local.ts`: canonical object
//! storage on a private local directory of the VPS.
//!
//! The on-disk layout is shared with TypeScript, so either runtime can read
//! what the other wrote:
//!
//! - objects live at `<root>/<prefix>/<key>` with a sibling
//!   `<key>.metadata.json` holding `{"version":1,"contentType":…,"sha256":…,
//!   "cacheControl":…}` (compact `JSON.stringify` output, same key order);
//! - every file is published exclusively: written to
//!   `.<name>.<uuid>.tmp` (`0600`, `O_EXCL`) and hard-linked into place, so an
//!   existing object is never overwritten;
//! - directories are `0700` and refused when they grant group/world access or
//!   are symbolic links;
//! - multipart uploads live in `<root>/.multipart/<uuid v4>/` with
//!   `manifest.json` and `part-00001.bin` files, and the ETag of a part and of
//!   an object is its SHA-256.
//!
//! `listObjects` walks the tree in the order Node produces: libuv `scandir`
//! returns names sorted by `strcmp` (byte order) and the TypeScript code then
//! applies a stable `Array.prototype.sort` with `String.prototype.localeCompare`.
//! Byte order is NOT equivalent to `localeCompare` even for ASCII (`"a" < "B"`,
//! `"_x" < "-x" < ".x"`, `"a_b" < "a-b"`), so the walk uses the ICU4X root
//! collator (tertiary strength, the `Intl.Collator` default that V8 uses for
//! the `en-US` default locale) after a byte-order pre-sort that reproduces the
//! tie order of the stable sort.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::{Arc, LazyLock};

use chrono::NaiveDateTime;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::config::{
    ObjectStorageConfig, ObjectStorageConfigError, ObjectStorageProvider,
    assert_vps_local_storage_root, resolve_absolute,
};
use super::s3::{sha256_hex, validate_completion_parts, validate_inventory_limit};
use super::{
    Inventory, MultipartPart, MultipartUpload, ObjectMetadata, ObjectStorage, Provider, PutObject,
    StorageError, StorageResult, StoredObject, validate_part_number, validate_relative_key,
};
use crate::js::trim as js_trim;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalMetadataRecord<'a> {
    version: u8,
    content_type: &'a str,
    sha256: &'a str,
    cache_control: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MultipartManifestRecord<'a> {
    version: u8,
    key: &'a str,
    content_type: &'a str,
    cache_control: Option<&'a str>,
}

struct LocalMetadata {
    content_type: String,
    sha256: String,
}

struct MultipartManifest {
    key: String,
    content_type: String,
    cache_control: Option<String>,
}

fn io(error: std::io::Error) -> StorageError {
    StorageError::Unavailable(error.to_string())
}

fn invalid(message: &'static str) -> StorageError {
    StorageError::Invalid(message)
}

/// `metadata.version === 1`: a JSON number equal to 1 (`1.0` included).
fn is_version_one(value: Option<&Value>) -> bool {
    value.and_then(Value::as_f64) == Some(1.0)
}

/// `cacheControl` must be present and `null` or a string.
fn cache_control_of(value: Option<&Value>) -> Result<Option<String>, ()> {
    match value {
        Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        _ => Err(()),
    }
}

fn non_blank_string(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(value)) if !js_trim(value).is_empty() => Some(value.clone()),
        _ => None,
    }
}

fn is_lower_hex_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `JSON.parse(await readFile(path, "utf8"))`.
fn read_json(path: &str) -> StorageResult<Value> {
    let raw = fs::read(path).map_err(io)?;
    serde_json::from_str(&String::from_utf8_lossy(&raw))
        .map_err(|error| StorageError::Unavailable(error.to_string()))
}

/// `metadataFrom`.
fn metadata_from(value: &Value) -> StorageResult<LocalMetadata> {
    const INVALID: &str = "VPS storage metadata is invalid.";
    let Value::Object(map) = value else {
        return Err(invalid(INVALID));
    };
    if !is_version_one(map.get("version")) {
        return Err(invalid(INVALID));
    }
    let content_type = non_blank_string(map.get("contentType")).ok_or(invalid(INVALID))?;
    let sha256 = match map.get("sha256") {
        Some(Value::String(value)) if is_lower_hex_sha256(value) => value.clone(),
        _ => return Err(invalid(INVALID)),
    };
    cache_control_of(map.get("cacheControl")).map_err(|()| invalid(INVALID))?;
    Ok(LocalMetadata {
        content_type,
        sha256,
    })
}

/// `manifestFrom`.
fn manifest_from(value: &Value) -> StorageResult<MultipartManifest> {
    const INVALID: &str = "VPS multipart manifest is invalid.";
    let Value::Object(map) = value else {
        return Err(invalid(INVALID));
    };
    if !is_version_one(map.get("version")) {
        return Err(invalid(INVALID));
    }
    let Some(Value::String(key)) = map.get("key") else {
        return Err(invalid(INVALID));
    };
    if validate_relative_key(key)? != *key {
        return Err(invalid(INVALID));
    }
    let content_type = non_blank_string(map.get("contentType")).ok_or(invalid(INVALID))?;
    let cache_control = cache_control_of(map.get("cacheControl")).map_err(|()| invalid(INVALID))?;
    Ok(MultipartManifest {
        key: key.clone(),
        content_type,
        cache_control,
    })
}

/// `validateUploadId`: a version 1-5 RFC 4122 UUID, case-insensitive.
fn validate_upload_id(upload_id: &str) -> StorageResult<&str> {
    let bytes = upload_id.as_bytes();
    let hex = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_hexdigit);
    let valid = bytes.len() == 36
        && [8, 13, 18, 23].iter().all(|&i| bytes[i] == b'-')
        && hex(0..8)
        && hex(9..13)
        && (b'1'..=b'5').contains(&bytes[14])
        && hex(15..18)
        && matches!(bytes[19].to_ascii_lowercase(), b'8' | b'9' | b'a' | b'b')
        && hex(20..23)
        && hex(24..36);
    if valid {
        Ok(upload_id)
    } else {
        Err(invalid("Multipart upload ID is invalid."))
    }
}

fn dirname(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => "/".to_owned(),
        Some(index) => path[..index].to_owned(),
        None => ".".to_owned(),
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `path.join(directory, name)` for a normalised absolute directory.
fn join(directory: &str, name: &str) -> String {
    resolve_absolute(directory, &[name])
}

fn temporary_path(target: &str) -> String {
    join(
        &dirname(target),
        &format!(".{}.{}.tmp", basename(target), uuid::Uuid::new_v4()),
    )
}

fn part_name(part_number: u32) -> String {
    format!("part-{part_number:05}.bin")
}

/// `stat.mtime`: a JavaScript `Date`, i.e. milliseconds.
fn mtime(stat: &fs::Metadata) -> Option<NaiveDateTime> {
    let modified = stat.modified().ok()?;
    let millis = match modified.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_millis()).ok()?,
        Err(before) => -i64::try_from(before.duration().as_millis()).ok()?,
    };
    chrono::DateTime::from_timestamp_millis(millis).map(|value| value.naive_utc())
}

fn ignore_missing(result: std::io::Result<()>) -> StorageResult<()> {
    match result {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(io(error)),
        _ => Ok(()),
    }
}

/// `rm(path, { recursive: true, force: true })`.
fn remove_tree(path: &str) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(stat) if stat.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
    .or_else(|error| {
        if error.kind() == ErrorKind::NotFound {
            Ok(())
        } else {
            Err(error)
        }
    })
}

/// `localeCompare` for the default (`en-US`) locale: ICU root collation.
static COLLATOR: LazyLock<icu_collator::CollatorBorrowed<'static>> = LazyLock::new(|| {
    icu_collator::CollatorBorrowed::try_new(
        Default::default(),
        icu_collator::options::CollatorOptions::default(),
    )
    .expect("compiled ICU root collation data")
});

/// Sorts directory entry names exactly like `readdir` + stable
/// `sort((left, right) => left.localeCompare(right))`.
pub fn sort_like_node_readdir(names: &mut [String]) {
    names.sort_by(|left, right| left.as_bytes().cmp(right.as_bytes()));
    names.sort_by(|left, right| COLLATOR.compare(left, right));
}

struct ResolvedObject {
    key: String,
    data_path: String,
    metadata_path: String,
}

#[derive(Debug)]
struct Inner {
    root: String,
    object_root: String,
    multipart_root: String,
}

/// `VpsLocalObjectStorage`.
#[derive(Debug, Clone)]
pub struct VpsLocalObjectStorage {
    inner: Arc<Inner>,
}

impl VpsLocalObjectStorage {
    pub fn new(config: &ObjectStorageConfig) -> Result<Self, ObjectStorageConfigError> {
        if config.provider != ObjectStorageProvider::VpsLocal || !config.required {
            return Err(ObjectStorageConfigError(
                "VpsLocalObjectStorage requires required vps_local configuration.".to_owned(),
            ));
        }
        let root = assert_vps_local_storage_root(&config.local_root)?;
        Ok(Self {
            inner: Arc::new(Inner {
                object_root: resolve_absolute(&root, &[&config.prefix]),
                multipart_root: resolve_absolute(&root, &[".multipart"]),
                root,
            }),
        })
    }

    /// The validated storage root.
    pub fn root(&self) -> &str {
        &self.inner.root
    }

    async fn run<T, F>(&self, operation: F) -> StorageResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Inner) -> StorageResult<T> + Send + 'static,
    {
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || operation(&inner))
            .await
            .map_err(|error| StorageError::Unavailable(error.to_string()))?
    }
}

impl Inner {
    fn resolve_object_path(&self, key: &str) -> StorageResult<ResolvedObject> {
        let key = validate_relative_key(key)?;
        let root = &self.object_root;
        let segments: Vec<&str> = key.split('/').collect();
        let candidate = resolve_absolute(root, &segments);
        if candidate == *root || !candidate.starts_with(&format!("{root}/")) {
            return Err(invalid(
                "Object storage key escapes the configured VPS storage root.",
            ));
        }
        Ok(ResolvedObject {
            key,
            metadata_path: format!("{candidate}.metadata.json"),
            data_path: candidate,
        })
    }

    fn upload_directory(&self, upload_id: &str) -> StorageResult<String> {
        let upload_id = validate_upload_id(upload_id)?;
        let root = &self.multipart_root;
        let candidate = resolve_absolute(root, &[upload_id]);
        if !candidate.starts_with(&format!("{root}/")) {
            return Err(invalid("Multipart upload path is invalid."));
        }
        Ok(candidate)
    }

    fn ensure_private_directory(&self, directory: &str) -> StorageResult<()> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)
            .map_err(io)?;
        let stat = fs::symlink_metadata(directory).map_err(io)?;
        if !stat.is_dir() || stat.file_type().is_symlink() {
            return Err(invalid("VPS storage directory is invalid."));
        }
        if stat.permissions().mode() & 0o077 != 0 {
            return Err(invalid(
                "VPS storage directory must not grant group or world access.",
            ));
        }
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).map_err(io)
    }

    fn write_exclusive(&self, target: &str, body: &[u8]) -> StorageResult<()> {
        self.ensure_private_directory(&dirname(target))?;
        let temporary = temporary_path(target);
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)?;
            file.write_all(body)?;
            drop(file);
            fs::hard_link(&temporary, target)
        })();
        let _ = fs::remove_file(&temporary);
        result.map_err(io)
    }

    fn read_metadata(&self, metadata_path: &str) -> StorageResult<LocalMetadata> {
        metadata_from(&read_json(metadata_path)?)
    }

    fn read_manifest(&self, directory: &str) -> StorageResult<MultipartManifest> {
        manifest_from(&read_json(&join(directory, "manifest.json"))?)
    }

    fn write_object(
        &self,
        key: &str,
        body: &[u8],
        content_type: &str,
        cache_control: Option<&str>,
    ) -> StorageResult<ObjectMetadata> {
        let resolved = self.resolve_object_path(key)?;
        let sha256 = sha256_hex(body);
        self.write_exclusive(&resolved.data_path, body)?;
        let record = serde_json::to_vec(&LocalMetadataRecord {
            version: 1,
            content_type,
            sha256: &sha256,
            cache_control,
        })
        .map_err(|error| StorageError::Unavailable(error.to_string()))?;
        if let Err(error) = self.write_exclusive(&resolved.metadata_path, &record) {
            let _ = fs::remove_file(&resolved.data_path);
            return Err(error);
        }
        self.head_object(&resolved.key)?
            .ok_or(invalid("VPS storage write was not visible after upload."))
    }

    fn get_object(&self, key: &str) -> StorageResult<StoredObject> {
        // Unreachable: a missing object is an error here.
        self.get(key, false)?
            .ok_or_else(|| invalid("VPS storage object is missing."))
    }

    /// The object; with `missing_is_none`, a missing data file is `None`
    /// (one `stat`, as `head_object` does), otherwise the error it always was.
    fn get(&self, key: &str, missing_is_none: bool) -> StorageResult<Option<StoredObject>> {
        let resolved = self.resolve_object_path(key)?;
        let stat = match fs::symlink_metadata(&resolved.data_path) {
            Ok(stat) => stat,
            Err(error) if missing_is_none && error.kind() == ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(io(error)),
        };
        if !stat.is_file() || stat.file_type().is_symlink() {
            return Err(invalid("VPS storage object is invalid."));
        }
        let body = {
            let mut file = match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&resolved.data_path)
            {
                Ok(file) => file,
                // Deleted between the stat and the open.
                Err(error) if missing_is_none && error.kind() == ErrorKind::NotFound => {
                    return Ok(None);
                }
                Err(error) => return Err(io(error)),
            };
            let mut body = Vec::new();
            std::io::Read::read_to_end(&mut file, &mut body).map_err(io)?;
            body
        };
        let metadata = self.read_metadata(&resolved.metadata_path)?;
        let sha256 = sha256_hex(&body);
        if sha256 != metadata.sha256 {
            return Err(StorageError::Checksum);
        }
        Ok(Some(StoredObject {
            metadata: ObjectMetadata {
                key: resolved.key,
                size: body.len() as u64,
                content_type: Some(metadata.content_type),
                etag: Some(sha256.clone()),
                sha256: Some(sha256),
                last_modified: mtime(&stat),
            },
            body: body.into(),
        }))
    }

    fn head_object(&self, key: &str) -> StorageResult<Option<ObjectMetadata>> {
        let resolved = self.resolve_object_path(key)?;
        let stat = match fs::symlink_metadata(&resolved.data_path) {
            Ok(stat) => stat,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io(error)),
        };
        if !stat.is_file() || stat.file_type().is_symlink() {
            return Err(invalid("VPS storage object is invalid."));
        }
        let metadata = self.read_metadata(&resolved.metadata_path)?;
        Ok(Some(ObjectMetadata {
            key: resolved.key,
            size: stat.len(),
            content_type: Some(metadata.content_type),
            etag: Some(metadata.sha256.clone()),
            sha256: Some(metadata.sha256),
            last_modified: mtime(&stat),
        }))
    }

    fn delete_object(&self, key: &str) -> StorageResult<()> {
        let resolved = self.resolve_object_path(key)?;
        ignore_missing(fs::remove_file(&resolved.data_path))?;
        ignore_missing(fs::remove_file(&resolved.metadata_path))
    }

    /// QF-4893 (WF-159): every key under the prefix (no metadata read), then
    /// the page after `start_after` in key byte order, with its metadata.
    fn list_objects_after(
        &self,
        prefix: Option<&str>,
        start_after: Option<&str>,
        limit: Option<u32>,
    ) -> StorageResult<Inventory> {
        let prefix = match prefix.filter(|prefix| !prefix.is_empty()) {
            Some(prefix) => Some(validate_relative_key(prefix)?),
            None => None,
        };
        let limit = validate_inventory_limit(limit)? as usize;
        let mut keys = Vec::new();
        collect_keys(&self.object_root, &self.object_root, prefix.as_deref(), &mut keys)?;
        keys.retain(|key| start_after.is_none_or(|after| key.as_str() > after));
        keys.sort_by(|left, right| left.as_bytes().cmp(right.as_bytes()));
        let truncated = keys.len() > limit;
        let mut objects = Vec::new();
        for key in keys.into_iter().take(limit) {
            if let Some(metadata) = self.head_object(&key)? {
                objects.push(metadata);
            }
        }
        Ok(Inventory { objects, truncated })
    }

    fn list_objects(&self, prefix: Option<&str>, limit: Option<u32>) -> StorageResult<Inventory> {
        let prefix = match prefix.filter(|prefix| !prefix.is_empty()) {
            Some(prefix) => Some(validate_relative_key(prefix)?),
            None => None,
        };
        let limit = validate_inventory_limit(limit)? as usize;
        let mut walk = Walk {
            storage: self,
            root: &self.object_root,
            prefix: prefix.as_deref(),
            limit,
            objects: Vec::new(),
            truncated: false,
        };
        walk.directory(&self.object_root)?;
        Ok(Inventory {
            objects: walk.objects,
            truncated: walk.truncated,
        })
    }

    fn create_multipart_upload(
        &self,
        key: &str,
        content_type: &str,
        cache_control: Option<&str>,
    ) -> StorageResult<MultipartUpload> {
        let key = validate_relative_key(key)?;
        if js_trim(content_type).is_empty() {
            return Err(invalid("Object storage content type is required."));
        }
        self.ensure_private_directory(&self.multipart_root)?;
        let upload_id = uuid::Uuid::new_v4().to_string();
        let directory = self.upload_directory(&upload_id)?;
        DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .map_err(io)?;
        let manifest = serde_json::to_vec(&MultipartManifestRecord {
            version: 1,
            key: &key,
            content_type,
            cache_control,
        })
        .map_err(|error| StorageError::Unavailable(error.to_string()))?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(join(&directory, "manifest.json"))
            .map_err(io)?;
        file.write_all(&manifest).map_err(io)?;
        Ok(MultipartUpload { key, upload_id })
    }

    fn upload_part(
        &self,
        upload: &MultipartUpload,
        part_number: u32,
        body: &[u8],
    ) -> StorageResult<MultipartPart> {
        let key = validate_relative_key(&upload.key)?;
        validate_part_number(part_number)?;
        let directory = self.upload_directory(&upload.upload_id)?;
        let manifest = self.read_manifest(&directory)?;
        if manifest.key != key {
            return Err(invalid("Multipart upload key does not match its manifest."));
        }
        let etag = sha256_hex(body);
        self.write_exclusive(&join(&directory, &part_name(part_number)), body)?;
        Ok(MultipartPart { part_number, etag })
    }

    fn complete_multipart_upload(
        &self,
        upload: &MultipartUpload,
        parts: &[MultipartPart],
    ) -> StorageResult<ObjectMetadata> {
        let key = validate_relative_key(&upload.key)?;
        validate_completion_parts(parts)?;
        let directory = self.upload_directory(&upload.upload_id)?;
        let manifest = self.read_manifest(&directory)?;
        if manifest.key != key {
            return Err(invalid("Multipart upload key does not match its manifest."));
        }
        let resolved = self.resolve_object_path(&key)?;
        self.ensure_private_directory(&dirname(&resolved.data_path))?;
        let temporary = temporary_path(&resolved.data_path);
        let mut published = false;
        let result = self.assemble(
            &directory,
            parts,
            &manifest,
            &resolved,
            &temporary,
            &mut published,
        );
        if result.is_err() && published {
            let _ = fs::remove_file(&resolved.data_path);
        }
        let _ = fs::remove_file(&temporary);
        let _ = remove_tree(&directory);
        result?;
        self.head_object(&key)?
            .ok_or(invalid("Completed multipart object is not available."))
    }

    fn assemble(
        &self,
        directory: &str,
        parts: &[MultipartPart],
        manifest: &MultipartManifest,
        resolved: &ResolvedObject,
        temporary: &str,
        published: &mut bool,
    ) -> StorageResult<()> {
        let mut handle = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(temporary)
            .map_err(io)?;
        let mut digest = Sha256::new();
        let mut sorted = parts.to_vec();
        sorted.sort_by_key(|part| part.part_number);
        for part in &sorted {
            let body = fs::read(join(directory, &part_name(part.part_number))).map_err(io)?;
            if sha256_hex(&body) != part.etag {
                return Err(invalid("Multipart part checksum does not match its ETag."));
            }
            handle.write_all(&body).map_err(io)?;
            digest.update(&body);
        }
        handle.sync_all().map_err(io)?;
        drop(handle);
        fs::hard_link(temporary, &resolved.data_path).map_err(io)?;
        *published = true;
        let sha256 = hex::encode(digest.finalize());
        let record = serde_json::to_vec(&LocalMetadataRecord {
            version: 1,
            content_type: &manifest.content_type,
            sha256: &sha256,
            cache_control: manifest.cache_control.as_deref(),
        })
        .map_err(|error| StorageError::Unavailable(error.to_string()))?;
        self.write_exclusive(&resolved.metadata_path, &record)
    }

    fn abort_multipart_upload(&self, upload: &MultipartUpload) -> StorageResult<()> {
        validate_relative_key(&upload.key)?;
        remove_tree(&self.upload_directory(&upload.upload_id)?).map_err(io)
    }
}

/// Every object key below `directory` under `prefix`, with the inventory
/// walk's rules (no symbolic links; metadata and temporary files skipped).
fn collect_keys(root: &str, directory: &str, prefix: Option<&str>, keys: &mut Vec<String>) -> StorageResult<()> {
    let reader = match fs::read_dir(directory) {
        Ok(reader) => reader,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io(error)),
    };
    for entry in reader {
        let entry = entry.map_err(io)?;
        let file_type = entry.file_type().map_err(io)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if file_type.is_symlink() {
            return Err(invalid("VPS storage inventory contains a symbolic link."));
        }
        let item_path = join(directory, &name);
        if file_type.is_dir() {
            collect_keys(root, &item_path, prefix, keys)?;
            continue;
        }
        if !file_type.is_file() || name.ends_with(".metadata.json") || name.contains(".tmp") {
            continue;
        }
        let key = Path::new(&item_path)
            .strip_prefix(root)
            .map(|relative| relative.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(prefix) = prefix
            && key != prefix
            && !key.starts_with(&format!("{prefix}/"))
        {
            continue;
        }
        keys.push(key);
    }
    Ok(())
}

struct Walk<'a> {
    storage: &'a Inner,
    root: &'a str,
    prefix: Option<&'a str>,
    limit: usize,
    objects: Vec<ObjectMetadata>,
    truncated: bool,
}

impl Walk<'_> {
    fn directory(&mut self, directory: &str) -> StorageResult<()> {
        if self.objects.len() >= self.limit {
            self.truncated = true;
            return Ok(());
        }
        let reader = match fs::read_dir(directory) {
            Ok(reader) => reader,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(io(error)),
        };
        let mut entries = Vec::new();
        for entry in reader {
            let entry = entry.map_err(io)?;
            let file_type = entry.file_type().map_err(io)?;
            entries.push((entry.file_name(), file_type));
        }
        // libuv `scandir` order (strcmp), then the stable `localeCompare` sort.
        entries.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
        let mut entries: Vec<(String, fs::FileType)> = entries
            .into_iter()
            .map(|(name, file_type)| (name.to_string_lossy().into_owned(), file_type))
            .collect();
        entries.sort_by(|left, right| COLLATOR.compare(&left.0, &right.0));
        for (name, file_type) in entries {
            if self.objects.len() >= self.limit {
                self.truncated = true;
                return Ok(());
            }
            if file_type.is_symlink() {
                return Err(invalid("VPS storage inventory contains a symbolic link."));
            }
            let item_path = join(directory, &name);
            if file_type.is_dir() {
                self.directory(&item_path)?;
                continue;
            }
            if !file_type.is_file() || name.ends_with(".metadata.json") || name.contains(".tmp") {
                continue;
            }
            let key = Path::new(&item_path)
                .strip_prefix(self.root)
                .map(|relative| relative.to_string_lossy().into_owned())
                .unwrap_or_default();
            if let Some(prefix) = self.prefix
                && key != prefix
                && !key.starts_with(&format!("{prefix}/"))
            {
                continue;
            }
            if let Some(metadata) = self.storage.head_object(&key)? {
                self.objects.push(metadata);
            }
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl ObjectStorage for VpsLocalObjectStorage {
    fn provider(&self) -> Provider {
        Provider::VpsLocal
    }

    fn presigned_urls(&self) -> bool {
        false
    }

    async fn put_object(&self, input: PutObject) -> StorageResult<ObjectMetadata> {
        if js_trim(&input.content_type).is_empty() {
            return Err(invalid("Object storage content type is required."));
        }
        self.run(move |inner| {
            inner.write_object(
                &input.key,
                &input.body,
                &input.content_type,
                input.cache_control.as_deref(),
            )
        })
        .await
    }

    async fn get_object(&self, key: &str) -> StorageResult<StoredObject> {
        let key = key.to_owned();
        self.run(move |inner| inner.get_object(&key)).await
    }

    async fn get_object_optional(&self, key: &str) -> StorageResult<Option<StoredObject>> {
        let key = key.to_owned();
        self.run(move |inner| inner.get(&key, true)).await
    }

    async fn head_object(&self, key: &str) -> StorageResult<Option<ObjectMetadata>> {
        let key = key.to_owned();
        self.run(move |inner| inner.head_object(&key)).await
    }

    async fn delete_object(&self, key: &str) -> StorageResult<()> {
        let key = key.to_owned();
        self.run(move |inner| inner.delete_object(&key)).await
    }

    async fn copy_object(&self, source: &str, destination: &str) -> StorageResult<ObjectMetadata> {
        let source = source.to_owned();
        let destination = destination.to_owned();
        self.run(move |inner| {
            let source = inner.get_object(&source)?;
            let content_type = source
                .metadata
                .content_type
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "application/octet-stream".to_owned());
            inner.write_object(&destination, &source.body, &content_type, None)
        })
        .await
    }

    async fn list_objects(
        &self,
        prefix: Option<&str>,
        limit: Option<u32>,
    ) -> StorageResult<Inventory> {
        let prefix = prefix.map(str::to_owned);
        self.run(move |inner| inner.list_objects(prefix.as_deref(), limit))
            .await
    }

    async fn list_objects_after(
        &self,
        prefix: Option<&str>,
        start_after: Option<&str>,
        limit: Option<u32>,
    ) -> StorageResult<Inventory> {
        let prefix = prefix.map(str::to_owned);
        let start_after = start_after.map(str::to_owned);
        self.run(move |inner| inner.list_objects_after(prefix.as_deref(), start_after.as_deref(), limit))
            .await
    }

    async fn create_multipart_upload(
        &self,
        key: &str,
        content_type: &str,
        cache_control: Option<&str>,
    ) -> StorageResult<MultipartUpload> {
        let key = key.to_owned();
        let content_type = content_type.to_owned();
        let cache_control = cache_control.map(str::to_owned);
        self.run(move |inner| {
            inner.create_multipart_upload(&key, &content_type, cache_control.as_deref())
        })
        .await
    }

    async fn upload_part(
        &self,
        upload: &MultipartUpload,
        part_number: u32,
        body: bytes::Bytes,
    ) -> StorageResult<MultipartPart> {
        let upload = upload.clone();
        self.run(move |inner| inner.upload_part(&upload, part_number, &body))
            .await
    }

    async fn complete_multipart_upload(
        &self,
        upload: &MultipartUpload,
        parts: &[MultipartPart],
    ) -> StorageResult<ObjectMetadata> {
        let upload = upload.clone();
        let parts = parts.to_vec();
        self.run(move |inner| inner.complete_multipart_upload(&upload, &parts))
            .await
    }

    async fn abort_multipart_upload(&self, upload: &MultipartUpload) -> StorageResult<()> {
        let upload = upload.clone();
        self.run(move |inner| inner.abort_multipart_upload(&upload))
            .await
    }

    async fn presigned_download_url(
        &self,
        key: &str,
        _ttl_seconds: Option<u32>,
    ) -> StorageResult<String> {
        validate_relative_key(key)?;
        Err(invalid(
            "VPS local object storage does not support presigned URLs; use an authorized server-streamed read.",
        ))
    }

    async fn presigned_upload_url(
        &self,
        key: &str,
        content_type: &str,
        sha256_base64: &str,
        _ttl_seconds: Option<u32>,
    ) -> StorageResult<String> {
        validate_relative_key(key)?;
        if js_trim(content_type).is_empty() || js_trim(sha256_base64).is_empty() {
            return Err(invalid("VPS local presigned upload request is invalid."));
        }
        Err(invalid(
            "VPS local object storage does not support presigned URLs; use an authenticated upload route.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_ids_follow_the_typescript_pattern() {
        validate_upload_id("123e4567-e89b-42d3-a456-426614174000").unwrap();
        validate_upload_id("123E4567-E89B-42D3-A456-426614174000").unwrap();
        for bad in [
            "",
            "123e4567-e89b-62d3-a456-426614174000",
            "123e4567-e89b-42d3-c456-426614174000",
            "123e4567e89b-42d3-a456-426614174000x",
            "../../../../../../../../../../../etc",
        ] {
            assert!(validate_upload_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn metadata_validation_matches_metadata_from() {
        let ok = serde_json::json!({"version": 1.0, "contentType": "a/b", "sha256": "0".repeat(64), "cacheControl": null});
        metadata_from(&ok).unwrap();
        for bad in [
            serde_json::json!([]),
            serde_json::json!(null),
            serde_json::json!({"version": 2, "contentType": "a/b", "sha256": "0".repeat(64), "cacheControl": null}),
            serde_json::json!({"version": 1, "contentType": " ", "sha256": "0".repeat(64), "cacheControl": null}),
            serde_json::json!({"version": 1, "contentType": "a/b", "sha256": "A".repeat(64), "cacheControl": null}),
            serde_json::json!({"version": 1, "contentType": "a/b", "sha256": "0".repeat(64)}),
            serde_json::json!({"version": 1, "contentType": "a/b", "sha256": "0".repeat(64), "cacheControl": 5}),
        ] {
            assert!(metadata_from(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn metadata_record_serializes_like_json_stringify() {
        let record = LocalMetadataRecord {
            version: 1,
            content_type: "text/plain; charset=\"utf-8\"\u{1}",
            sha256: "ab",
            cache_control: None,
        };
        assert_eq!(
            String::from_utf8(serde_json::to_vec(&record).unwrap()).unwrap(),
            r#"{"version":1,"contentType":"text/plain; charset=\"utf-8\"\u0001","sha256":"ab","cacheControl":null}"#
        );
    }

    #[test]
    fn readdir_order_is_locale_compare() {
        let mut names: Vec<String> = [
            "B", "a", "_x", "-x", ".x", "10", "9", "A", "a.pdf", "a-b", "a_b", "aB", "ab", "Ab",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        sort_like_node_readdir(&mut names);
        // Output of Node 22 `[...].sort((a, b) => a.localeCompare(b))`.
        assert_eq!(
            names.join(" "),
            "_x -x .x 10 9 a A a_b a-b a.pdf ab aB Ab B"
        );
    }

    #[test]
    fn paths_mirror_node_path() {
        assert_eq!(dirname("/a/b"), "/a");
        assert_eq!(dirname("/a"), "/");
        assert_eq!(basename("/a/b.txt"), "b.txt");
        assert_eq!(join("/a", "b"), "/a/b");
        assert_eq!(part_name(1), "part-00001.bin");
        assert_eq!(part_name(10_000), "part-10000.bin");
    }
}
