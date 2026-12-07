//! `VpsLocalObjectStorage` round trips in a private temporary root, plus
//! layout interoperability with the TypeScript adapter.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use bytes::Bytes;
use serde_json::json;
use sha2::{Digest, Sha256};
use wf_foundation::storage::config::ObjectStorageConfig;
use wf_foundation::storage::vps_local::VpsLocalObjectStorage;
use wf_foundation::storage::{MultipartPart, ObjectStorage, PutObject, StorageError};

fn storage(root: &Path, prefix: &str) -> VpsLocalObjectStorage {
    let root = root.to_str().unwrap().to_owned();
    let prefix = prefix.to_owned();
    let config = ObjectStorageConfig::from_environment(move |name| match name {
        "WELLFRIEND_OBJECT_STORAGE_PROVIDER" => Some("vps_local".into()),
        "WELLFRIEND_OBJECT_STORAGE_REQUIRED" => Some("true".into()),
        "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT" => Some(root.clone()),
        "WELLFRIEND_OBJECT_STORAGE_PREFIX" => Some(prefix.clone()),
        _ => None,
    })
    .unwrap();
    VpsLocalObjectStorage::new(&config).unwrap()
}

fn put(key: &str, body: &'static [u8], content_type: &str) -> PutObject {
    PutObject {
        key: key.into(),
        body: Bytes::from_static(body),
        content_type: content_type.into(),
        cache_control: None,
    }
}

fn sha(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777
}

fn message(error: StorageError) -> String {
    error.to_string()
}

#[tokio::test]
async fn put_get_head_delete_copy_round_trip() {
    let dir = common::private_dir();
    let store = storage(dir.path(), "wellfriend");
    assert!(!store.presigned_urls());

    let written = store
        .put_object(PutObject {
            cache_control: Some("private, max-age=60".into()),
            ..put(" docs/report.pdf ", b"%PDF-1.7 body", "application/pdf")
        })
        .await
        .unwrap();
    assert_eq!(written.key, "docs/report.pdf");
    assert_eq!(written.size, 13);
    assert_eq!(written.content_type.as_deref(), Some("application/pdf"));
    assert_eq!(
        written.sha256.as_deref(),
        Some(sha(b"%PDF-1.7 body").as_str())
    );
    assert_eq!(written.etag, written.sha256);
    assert!(written.last_modified.is_some());

    // Layout and custody: shared with TypeScript.
    let object_root = dir.path().join("wellfriend");
    let data = object_root.join("docs/report.pdf");
    let metadata = object_root.join("docs/report.pdf.metadata.json");
    assert_eq!(std::fs::read(&data).unwrap(), b"%PDF-1.7 body");
    assert_eq!(
        std::fs::read_to_string(&metadata).unwrap(),
        format!(
            r#"{{"version":1,"contentType":"application/pdf","sha256":"{}","cacheControl":"private, max-age=60"}}"#,
            sha(b"%PDF-1.7 body")
        )
    );
    assert_eq!(mode(&data), 0o600);
    assert_eq!(mode(&metadata), 0o600);
    assert_eq!(mode(&object_root), 0o700);
    assert_eq!(mode(&object_root.join("docs")), 0o700);
    // No temporary files remain.
    let names: Vec<_> = std::fs::read_dir(object_root.join("docs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");

    // Objects are immutable: a second put of the same key is refused.
    assert!(matches!(
        store
            .put_object(put("docs/report.pdf", b"other", "text/plain"))
            .await,
        Err(StorageError::Unavailable(_))
    ));
    assert_eq!(std::fs::read(&data).unwrap(), b"%PDF-1.7 body");

    let read = store.get_object("docs/report.pdf").await.unwrap();
    assert_eq!(&read.body[..], b"%PDF-1.7 body");
    assert_eq!(read.metadata, written);

    let head = store.head_object("docs/report.pdf").await.unwrap().unwrap();
    assert_eq!(head, written);
    assert!(
        store
            .head_object("docs/missing.pdf")
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        store.get_object("docs/missing.pdf").await,
        Err(StorageError::Unavailable(_))
    ));

    let copied = store
        .copy_object("docs/report.pdf", "copies/report.pdf")
        .await
        .unwrap();
    assert_eq!(copied.content_type.as_deref(), Some("application/pdf"));
    assert_eq!(copied.sha256, written.sha256);
    assert!(
        std::fs::read_to_string(object_root.join("copies/report.pdf.metadata.json"))
            .unwrap()
            .ends_with(r#""cacheControl":null}"#)
    );

    store.delete_object("docs/report.pdf").await.unwrap();
    assert!(
        store
            .head_object("docs/report.pdf")
            .await
            .unwrap()
            .is_none()
    );
    assert!(!metadata.exists());
    // Deleting a missing object is not an error.
    store.delete_object("docs/report.pdf").await.unwrap();

    assert_eq!(
        message(
            store
                .put_object(put("docs/blank", b"x", " \t"))
                .await
                .unwrap_err()
        ),
        "invalid object storage request: Object storage content type is required."
    );
}

/// A read that may miss answers `None` for a missing object (no separate
/// `head_object`), returns a present one verified, and still refuses
/// tampered bytes and unsafe keys.
#[tokio::test]
async fn an_optional_read_answers_none_for_a_missing_object() {
    let dir = common::private_dir();
    let store = storage(dir.path(), "wellfriend");
    store
        .put_object(put("stages/1/intake", b"unit", "application/octet-stream"))
        .await
        .unwrap();
    assert!(
        store
            .get_object_optional("stages/1/missing")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .get_object_optional("stages/2/intake")
            .await
            .unwrap()
            .is_none(),
        "a missing directory is a miss too"
    );
    let found = store
        .get_object_optional("stages/1/intake")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&found.body[..], b"unit");
    assert_eq!(
        found.metadata,
        store.head_object("stages/1/intake").await.unwrap().unwrap()
    );
    assert!(matches!(
        store.get_object("stages/1/missing").await,
        Err(StorageError::Unavailable(_))
    ));
    assert!(matches!(
        store.get_object_optional("../escape").await,
        Err(StorageError::InvalidKey)
    ));
    std::fs::write(dir.path().join("wellfriend/stages/1/intake"), b"tamp").unwrap();
    assert!(matches!(
        store.get_object_optional("stages/1/intake").await,
        Err(StorageError::Checksum)
    ));
}

#[tokio::test]
async fn keys_and_upload_ids_are_traversal_safe() {
    let dir = common::private_dir();
    let store = storage(dir.path(), "wellfriend");
    for key in [
        "../escape",
        "a/../../escape",
        "/abs",
        "a\\b",
        "a//b",
        "./a",
        "",
        "a/",
    ] {
        assert!(
            matches!(
                store.put_object(put(key, b"x", "text/plain")).await,
                Err(StorageError::InvalidKey)
            ),
            "{key:?}"
        );
        assert!(matches!(
            store.get_object(key).await,
            Err(StorageError::InvalidKey)
        ));
        assert!(matches!(
            store.head_object(key).await,
            Err(StorageError::InvalidKey)
        ));
        assert!(matches!(
            store.delete_object(key).await,
            Err(StorageError::InvalidKey)
        ));
    }
    assert!(!dir.path().join("escape").exists());
    let upload = wf_foundation::storage::MultipartUpload {
        key: "a.bin".into(),
        upload_id: "../../../../etc".into(),
    };
    assert_eq!(
        message(
            store
                .upload_part(&upload, 1, Bytes::from_static(b"x"))
                .await
                .unwrap_err()
        ),
        "invalid object storage request: Multipart upload ID is invalid."
    );
    assert!(store.abort_multipart_upload(&upload).await.is_err());
    assert!(matches!(
        store.list_objects(Some("../x"), None).await,
        Err(StorageError::InvalidKey)
    ));
}

#[tokio::test]
async fn checksum_tampering_and_symlinks_are_refused() {
    let dir = common::private_dir();
    let store = storage(dir.path(), "wellfriend");
    store
        .put_object(put("t/a.txt", b"original", "text/plain"))
        .await
        .unwrap();
    let data = dir.path().join("wellfriend/t/a.txt");

    // Same length, different bytes: only the checksum can notice.
    std::fs::write(&data, b"tampered").unwrap();
    assert!(matches!(
        store.get_object("t/a.txt").await,
        Err(StorageError::Checksum)
    ));

    // A symbolic link in place of the data file is never followed.
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, b"original").unwrap();
    std::fs::remove_file(&data).unwrap();
    std::os::unix::fs::symlink(&outside, &data).unwrap();
    for result in [
        store.get_object("t/a.txt").await.map(|_| ()),
        store.head_object("t/a.txt").await.map(|_| ()),
    ] {
        assert_eq!(
            message(result.unwrap_err()),
            "invalid object storage request: VPS storage object is invalid."
        );
    }
    assert_eq!(
        message(store.list_objects(None, None).await.unwrap_err()),
        "invalid object storage request: VPS storage inventory contains a symbolic link."
    );
    std::fs::remove_file(&data).unwrap();

    // Corrupt metadata is reported as invalid.
    std::fs::write(&data, b"original").unwrap();
    std::fs::write(
        dir.path().join("wellfriend/t/a.txt.metadata.json"),
        br#"{"version":1,"contentType":"text/plain","sha256":"nope","cacheControl":null}"#,
    )
    .unwrap();
    assert_eq!(
        message(store.head_object("t/a.txt").await.unwrap_err()),
        "invalid object storage request: VPS storage metadata is invalid."
    );

    // A symlinked directory and a group-readable directory are refused.
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.path().join("wellfriend/linked")).unwrap();
    assert_eq!(
        message(
            store
                .put_object(put("linked/x.txt", b"x", "text/plain"))
                .await
                .unwrap_err()
        ),
        "invalid object storage request: VPS storage directory is invalid."
    );
    assert!(!elsewhere.join("x.txt").exists());
    std::fs::set_permissions(
        dir.path().join("wellfriend/t"),
        std::fs::Permissions::from_mode(0o750),
    )
    .unwrap();
    assert_eq!(
        message(
            store
                .put_object(put("t/b.txt", b"x", "text/plain"))
                .await
                .unwrap_err()
        ),
        "invalid object storage request: VPS storage directory must not grant group or world access."
    );
}

#[tokio::test]
async fn list_orders_like_locale_compare_and_truncates() {
    let dir = common::private_dir();
    let store = storage(dir.path(), "wellfriend");
    let keys = [
        "b/Zeta.txt",
        "b/alpha.txt",
        "b/_under.txt",
        "b/-dash.txt",
        "b/10.txt",
        "b/9.txt",
        "a.txt",
        "B.txt",
        "bb/x.txt",
    ];
    for key in keys {
        store
            .put_object(put(key, b"x", "text/plain"))
            .await
            .unwrap();
    }
    // Leftover temporaries and metadata are never listed.
    std::fs::write(dir.path().join("wellfriend/b/.x.tmp"), b"x").unwrap();

    let all = store.list_objects(None, None).await.unwrap();
    let listed: Vec<_> = all.objects.iter().map(|o| o.key.as_str()).collect();
    assert_eq!(
        listed,
        [
            "a.txt",
            "b/_under.txt",
            "b/-dash.txt",
            "b/10.txt",
            "b/9.txt",
            "b/alpha.txt",
            "b/Zeta.txt",
            "B.txt",
            "bb/x.txt",
        ]
    );
    assert!(!all.truncated);
    assert!(all.objects.iter().all(|o| o.sha256.is_some()));

    let prefixed = store.list_objects(Some("b"), None).await.unwrap();
    assert_eq!(prefixed.objects.len(), 6);
    assert!(prefixed.objects.iter().all(|o| o.key.starts_with("b/")));
    let exact = store.list_objects(Some("a.txt"), None).await.unwrap();
    assert_eq!(exact.objects.len(), 1);

    let limited = store.list_objects(None, Some(3)).await.unwrap();
    assert_eq!(limited.objects.len(), 3);
    assert!(limited.truncated);
    let exact_limit = store.list_objects(Some("bb"), Some(1)).await.unwrap();
    assert_eq!(exact_limit.objects.len(), 1);
    // TypeScript marks truncation on the next directory entry seen at the
    // limit, even the object's own `.metadata.json` sibling.
    assert!(exact_limit.truncated);

    for bad in [0, 10_001] {
        assert_eq!(
            message(store.list_objects(None, Some(bad)).await.unwrap_err()),
            "invalid object storage request: Object storage inventory limit must be between 1 and 10000."
        );
    }
    // An absent object root lists as empty.
    let empty = common::private_dir();
    let none = storage(empty.path(), "unused")
        .list_objects(None, None)
        .await
        .unwrap();
    assert!(none.objects.is_empty() && !none.truncated);
}

#[tokio::test]
async fn multipart_upload_lifecycle() {
    let dir = common::private_dir();
    let store = storage(dir.path(), "wellfriend");
    let upload = store
        .create_multipart_upload("big/file.bin", "application/octet-stream", Some("no-store"))
        .await
        .unwrap();
    assert_eq!(upload.key, "big/file.bin");
    let upload_dir = dir.path().join(".multipart").join(&upload.upload_id);
    assert_eq!(mode(&dir.path().join(".multipart")), 0o700);
    assert_eq!(mode(&upload_dir), 0o700);
    assert_eq!(
        std::fs::read_to_string(upload_dir.join("manifest.json")).unwrap(),
        r#"{"version":1,"key":"big/file.bin","contentType":"application/octet-stream","cacheControl":"no-store"}"#
    );
    assert_eq!(mode(&upload_dir.join("manifest.json")), 0o600);

    let second = store
        .upload_part(&upload, 2, Bytes::from_static(b"-world"))
        .await
        .unwrap();
    let first = store
        .upload_part(&upload, 1, Bytes::from_static(b"hello"))
        .await
        .unwrap();
    assert_eq!(first.etag, sha(b"hello"));
    assert!(upload_dir.join("part-00001.bin").exists());
    assert!(upload_dir.join("part-00002.bin").exists());
    // A part is written once.
    assert!(
        store
            .upload_part(&upload, 1, Bytes::from_static(b"again"))
            .await
            .is_err()
    );
    let mismatched = wf_foundation::storage::MultipartUpload {
        key: "other.bin".into(),
        upload_id: upload.upload_id.clone(),
    };
    assert_eq!(
        message(
            store
                .upload_part(&mismatched, 3, Bytes::from_static(b"x"))
                .await
                .unwrap_err()
        ),
        "invalid object storage request: Multipart upload key does not match its manifest."
    );
    assert_eq!(
        message(
            store
                .complete_multipart_upload(&upload, &[])
                .await
                .unwrap_err()
        ),
        "invalid object storage request: Multipart completion requires at least one part."
    );
    assert_eq!(
        message(
            store
                .complete_multipart_upload(&upload, &[first.clone(), first.clone()])
                .await
                .unwrap_err()
        ),
        "invalid object storage request: Multipart completion contains a duplicate part number."
    );
    assert!(
        store
            .upload_part(&upload, 0, Bytes::from_static(b"x"))
            .await
            .is_err()
    );

    let completed = store
        .complete_multipart_upload(&upload, &[second, first])
        .await
        .unwrap();
    assert_eq!(completed.size, 11);
    assert_eq!(
        completed.sha256.as_deref(),
        Some(sha(b"hello-world").as_str())
    );
    assert!(!upload_dir.exists(), "completion removes the upload");
    let read = store.get_object("big/file.bin").await.unwrap();
    assert_eq!(&read.body[..], b"hello-world");
    assert!(
        std::fs::read_to_string(dir.path().join("wellfriend/big/file.bin.metadata.json"))
            .unwrap()
            .ends_with(r#""cacheControl":"no-store"}"#)
    );

    // A part whose ETag does not match fails and destroys the upload.
    let failing = store
        .create_multipart_upload("big/bad.bin", "text/plain", None)
        .await
        .unwrap();
    store
        .upload_part(&failing, 1, Bytes::from_static(b"abc"))
        .await
        .unwrap();
    let forged = MultipartPart {
        part_number: 1,
        etag: sha(b"xyz"),
    };
    assert_eq!(
        message(
            store
                .complete_multipart_upload(&failing, &[forged])
                .await
                .unwrap_err()
        ),
        "invalid object storage request: Multipart part checksum does not match its ETag."
    );
    assert!(
        !dir.path()
            .join(".multipart")
            .join(&failing.upload_id)
            .exists()
    );
    assert!(store.head_object("big/bad.bin").await.unwrap().is_none());

    // Abort removes the upload; aborting twice is fine.
    let aborted = store
        .create_multipart_upload("big/aborted.bin", "text/plain", None)
        .await
        .unwrap();
    store.abort_multipart_upload(&aborted).await.unwrap();
    assert!(
        !dir.path()
            .join(".multipart")
            .join(&aborted.upload_id)
            .exists()
    );
    store.abort_multipart_upload(&aborted).await.unwrap();

    assert_eq!(
        message(
            store
                .create_multipart_upload("big/x.bin", " ", None)
                .await
                .unwrap_err()
        ),
        "invalid object storage request: Object storage content type is required."
    );
}

#[tokio::test]
async fn presigned_urls_are_not_supported() {
    let dir = common::private_dir();
    let store = storage(dir.path(), "wellfriend");
    assert_eq!(
        message(
            store
                .presigned_download_url("a.txt", Some(60))
                .await
                .unwrap_err()
        ),
        "invalid object storage request: VPS local object storage does not support presigned URLs; use an authorized server-streamed read."
    );
    assert_eq!(
        message(
            store
                .presigned_upload_url("a.txt", "text/plain", "x", None)
                .await
                .unwrap_err()
        ),
        "invalid object storage request: VPS local object storage does not support presigned URLs; use an authenticated upload route."
    );
    assert_eq!(
        message(
            store
                .presigned_upload_url("a.txt", " ", "x", None)
                .await
                .unwrap_err()
        ),
        "invalid object storage request: VPS local presigned upload request is invalid."
    );
    assert!(matches!(
        store.presigned_download_url("../a", None).await,
        Err(StorageError::InvalidKey)
    ));
}

/// `localeCompare` parity on a wider name set (skipped without Node).
#[test]
fn collation_matches_node_locale_compare() {
    let names: Vec<String> = [
        "a",
        "A",
        "b",
        "B",
        "_",
        "-",
        ".",
        "~",
        "!",
        "0",
        "9",
        "10",
        "a.b",
        "a-b",
        "a_b",
        "a b",
        "ab",
        "aB",
        "Ab",
        "AB",
        "é",
        "e",
        "E",
        "f",
        "ß",
        "ss",
        "z",
        "Z",
        "ä",
        "æ",
        "ø",
        "ö",
        "日本",
        "中文",
        "😀",
        "#",
        "$",
        "%",
        "&",
        "(",
        ")",
        "+",
        ",",
        ";",
        "=",
        "@",
        "[",
        "]",
        "^",
        "`",
        "{",
        "}",
        "'",
        "x.metadata",
        "x.pdf",
        "x-1",
        "x_1",
        "x1",
        "X1",
        "upload.tmp",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    // Node sees names in libuv `scandir` (byte) order, then sorts stably.
    let mut readdir_order = names.clone();
    readdir_order.sort_by(|l, r| l.as_bytes().cmp(r.as_bytes()));
    let Some(expected) = common::ts_oracle("collate", &json!({ "names": readdir_order })) else {
        return;
    };
    let node_order: Vec<String> = serde_json::from_value(expected["sorted"].clone()).unwrap();
    let mut sorted = names;
    sorted.reverse();
    wf_foundation::storage::vps_local::sort_like_node_readdir(&mut sorted);
    assert_eq!(sorted, node_order);
}
