//! `S3ObjectStorage` checks: presigned URLs byte-identical with
//! `@aws-sdk/s3-request-presigner` (fixed vectors produced by the TypeScript
//! code, plus a live differential run when Node is available), and every
//! adapter operation against a local in-process fake S3 endpoint that records
//! the wire requests of the official Rust SDK.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes as AxumBytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use percent_encoding::percent_decode_str;
use serde_json::json;
use sha2::{Digest, Sha256};
use wf_foundation::storage::config::ObjectStorageConfig;
use wf_foundation::storage::s3::{PresignOperation, PresignTarget, S3ObjectStorage, presign_url};
use wf_foundation::storage::{ObjectStorage, PutObject, StorageError};

fn at(rfc3339: &str) -> SystemTime {
    let parsed = chrono::DateTime::parse_from_rfc3339(rfc3339).unwrap();
    UNIX_EPOCH + Duration::from_millis(parsed.timestamp_millis() as u64)
}

struct Vector {
    endpoint: &'static str,
    region: &'static str,
    bucket: &'static str,
    access_key_id: &'static str,
    secret_access_key: &'static str,
    key: &'static str,
    put_sha256: Option<&'static str>,
    expires_in: u32,
    signing_date: &'static str,
    /// `getSignedUrl` output of `@aws-sdk/s3-request-presigner` 3.1075.0.
    expected: &'static str,
}

const VECTORS: &[Vector] = &[
    Vector {
        endpoint: "https://de-s3.storage.bunnycdn.com",
        region: "de",
        bucket: "zone",
        access_key_id: "zone",
        secret_access_key: "secret",
        key: "wellfriend/a b/c+d.pdf",
        put_sha256: None,
        expires_in: 300,
        signing_date: "2026-01-02T03:04:05Z",
        expected: "https://de-s3.storage.bunnycdn.com/zone/wellfriend/a%20b/c%2Bd.pdf?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Content-Sha256=UNSIGNED-PAYLOAD&X-Amz-Credential=zone%2F20260102%2Fde%2Fs3%2Faws4_request&X-Amz-Date=20260102T030405Z&X-Amz-Expires=300&X-Amz-Signature=e41bca5c996b0940ed54b95cfc404e85f7530468b158c6b1aec98b0f0d6a6699&X-Amz-SignedHeaders=host&x-amz-checksum-mode=ENABLED&x-id=GetObject",
    },
    Vector {
        endpoint: "https://de-s3.storage.bunnycdn.com",
        region: "de",
        bucket: "zone",
        access_key_id: "zone",
        secret_access_key: "secret",
        key: "wellfriend/a b/c+d.pdf",
        put_sha256: Some("47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="),
        expires_in: 300,
        signing_date: "2026-01-02T03:04:05Z",
        expected: "https://de-s3.storage.bunnycdn.com/zone/wellfriend/a%20b/c%2Bd.pdf?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Content-Sha256=UNSIGNED-PAYLOAD&X-Amz-Credential=zone%2F20260102%2Fde%2Fs3%2Faws4_request&X-Amz-Date=20260102T030405Z&X-Amz-Expires=300&X-Amz-Signature=9108ae4178dc104775c7a5f8dd2b0fab56bc667a8e500e391bb8267fcb1f458a&X-Amz-SignedHeaders=host&x-amz-checksum-sha256=47DEQpj8HBSa%2B%2FTImW%2B5JCeuQeRkm5NMpJWZG3hSuFU%3D&x-id=PutObject",
    },
    Vector {
        endpoint: "http://127.0.0.1:9000",
        region: "us-east-1",
        bucket: "wellfriend",
        access_key_id: "reader",
        secret_access_key: "read/secret+x",
        key: "tenant/\u{fc}/(x)!*'~.pdf",
        put_sha256: None,
        expires_in: 900,
        signing_date: "2026-10-21T23:59:59Z",
        expected: "http://127.0.0.1:9000/wellfriend/tenant/%C3%BC/%28x%29%21%2A%27~.pdf?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Content-Sha256=UNSIGNED-PAYLOAD&X-Amz-Credential=reader%2F20261021%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20261021T235959Z&X-Amz-Expires=900&X-Amz-Signature=c52e358190b5d950a5e631ef2f172fc8ebdc0f8e39749481aa259ceec92cf86b&X-Amz-SignedHeaders=host&x-amz-checksum-mode=ENABLED&x-id=GetObject",
    },
    Vector {
        endpoint: "https://minio.example/base/",
        region: "eu-west-1",
        bucket: "b-1",
        access_key_id: "writer",
        secret_access_key: "s",
        key: "p/a//b.bin",
        put_sha256: Some("n4bQgYhMfWWaL+qgxVrQFaO/TxsrC4Is0V1sFbDwCgg="),
        expires_in: 1,
        signing_date: "2026-03-04T05:06:07.890Z",
        expected: "https://minio.example/base/b-1/p/a//b.bin?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Content-Sha256=UNSIGNED-PAYLOAD&X-Amz-Credential=writer%2F20260304%2Feu-west-1%2Fs3%2Faws4_request&X-Amz-Date=20260304T050607Z&X-Amz-Expires=1&X-Amz-Signature=da3bc9c1ffb03b5385e5e8a31c0bb1f37d49a2ac15f4f74245587175d3d7056f&X-Amz-SignedHeaders=host&x-amz-checksum-sha256=n4bQgYhMfWWaL%2BqgxVrQFaO%2FTxsrC4Is0V1sFbDwCgg%3D&x-id=PutObject",
    },
    Vector {
        endpoint: "http://[::1]:9000",
        region: "de",
        bucket: "zone",
        access_key_id: "zone",
        secret_access_key: "pw",
        key: "wellfriend/x",
        put_sha256: None,
        expires_in: 60,
        signing_date: "2026-01-01T00:00:00Z",
        expected: "http://[::1]:9000/zone/wellfriend/x?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Content-Sha256=UNSIGNED-PAYLOAD&X-Amz-Credential=zone%2F20260101%2Fde%2Fs3%2Faws4_request&X-Amz-Date=20260101T000000Z&X-Amz-Expires=60&X-Amz-Signature=d20edc2355fa8b4113c2169b467857d1d1e7999d5512da9c708438cb8430f3ce&X-Amz-SignedHeaders=host&x-amz-checksum-mode=ENABLED&x-id=GetObject",
    },
];

fn rust_presign(vector: &Vector) -> String {
    let target = PresignTarget::new(vector.endpoint, vector.region, vector.bucket).unwrap();
    presign_url(
        &target,
        vector.access_key_id,
        vector.secret_access_key,
        vector.key,
        match vector.put_sha256 {
            Some(sha256_base64) => PresignOperation::PutObject { sha256_base64 },
            None => PresignOperation::GetObject,
        },
        vector.expires_in,
        at(vector.signing_date),
    )
}

#[test]
fn presigned_urls_match_typescript_vectors() {
    for vector in VECTORS {
        assert_eq!(rust_presign(vector), vector.expected, "{}", vector.key);
    }
}

/// Live differential run over the vectors and a few generated keys.
#[test]
fn presigned_urls_match_live_typescript() {
    let extra = [
        "wellfriend/日本/ファイル 1.pdf",
        "wellfriend/a&b=c?d#e%f",
        "wellfriend/\u{1f600}",
    ];
    for (index, key) in VECTORS.iter().map(|v| v.key).chain(extra).enumerate() {
        let vector = &VECTORS[index % VECTORS.len()];
        let input = json!({
            "endpoint": vector.endpoint,
            "region": vector.region,
            "bucket": vector.bucket,
            "accessKeyId": vector.access_key_id,
            "secretAccessKey": vector.secret_access_key,
            "key": key,
            "operation": if vector.put_sha256.is_some() { "put" } else { "get" },
            "contentType": "application/pdf",
            "sha256Base64": vector.put_sha256,
            "expiresIn": vector.expires_in,
            "signingDate": vector.signing_date,
        });
        let Some(expected) = common::ts_oracle("presign", &input) else {
            return;
        };
        let actual = rust_presign(&Vector { key, ..*vector });
        assert_eq!(actual, expected["url"].as_str().unwrap(), "{key}");
    }
}

// --- fake S3 endpoint -------------------------------------------------------

#[derive(Clone, Debug)]
struct StoredRecord {
    body: Vec<u8>,
    content_type: Option<String>,
    cache_control: Option<String>,
    meta_sha256: Option<String>,
}

#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    path: String,
    query: BTreeMap<String, String>,
    headers: HeaderMap,
}

impl Recorded {
    fn credential(&self) -> String {
        let auth = self
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        auth.split("Credential=")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .unwrap_or_default()
            .to_owned()
    }

    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    }
}

/// An open multipart upload: its key, its object headers and its parts.
type FakeUpload = (String, StoredRecord, BTreeMap<u32, Vec<u8>>);

#[derive(Default)]
struct FakeState {
    objects: BTreeMap<String, StoredRecord>,
    uploads: BTreeMap<String, FakeUpload>,
    requests: Vec<Recorded>,
    page_size: usize,
}

type Shared = Arc<Mutex<FakeState>>;

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn etag_of(body: &[u8]) -> String {
    format!("\"{}\"", hex::encode(&Sha256::digest(body)[..16]))
}

const LAST_MODIFIED: &str = "Fri, 02 Jan 2026 03:04:05 GMT";

fn object_headers(record: &StoredRecord) -> Vec<(String, String)> {
    let mut headers = vec![
        ("content-length".to_owned(), record.body.len().to_string()),
        ("etag".to_owned(), etag_of(&record.body)),
        ("last-modified".to_owned(), LAST_MODIFIED.to_owned()),
    ];
    if let Some(value) = &record.content_type {
        headers.push(("content-type".into(), value.clone()));
    }
    if let Some(value) = &record.cache_control {
        headers.push(("cache-control".into(), value.clone()));
    }
    if let Some(value) = &record.meta_sha256 {
        headers.push(("x-amz-meta-wellfriend-sha256".into(), value.clone()));
    }
    headers
}

fn respond(status: StatusCode, headers: Vec<(String, String)>, body: Vec<u8>) -> Response {
    let mut response = (status, body).into_response();
    // Only the headers the fake chooses: no default `application/octet-stream`.
    response.headers_mut().remove("content-type");
    for (name, value) in headers {
        response.headers_mut().insert(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
    }
    response
}

fn xml(body: String) -> Response {
    respond(
        StatusCode::OK,
        vec![("content-type".into(), "application/xml".into())],
        body.into_bytes(),
    )
}

async fn fake_s3(
    axum::extract::State(state): axum::extract::State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: AxumBytes,
) -> Response {
    let query: BTreeMap<String, String> = uri
        .query()
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (
                percent_decode_str(k).decode_utf8_lossy().into_owned(),
                percent_decode_str(v).decode_utf8_lossy().into_owned(),
            )
        })
        .collect();
    let path = percent_decode_str(uri.path())
        .decode_utf8_lossy()
        .into_owned();
    let mut state = state.lock().unwrap();
    state.requests.push(Recorded {
        method: method.to_string(),
        path: path.clone(),
        query: query.clone(),
        headers: headers.clone(),
    });
    let Some(rest) = path.strip_prefix("/bucket") else {
        return respond(StatusCode::NOT_FOUND, vec![], vec![]);
    };
    let key = rest.trim_start_matches('/').to_owned();
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };

    match (method.as_str(), key.is_empty()) {
        ("GET", true) if query.get("list-type").map(String::as_str) == Some("2") => {
            let prefix = query.get("prefix").cloned().unwrap_or_default();
            let max_keys: usize = query.get("max-keys").and_then(|v| v.parse().ok()).unwrap_or(1000);
            let start: usize = query
                .get("continuation-token")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let matching: Vec<_> = state
                .objects
                .iter()
                .filter(|(k, _)| k.starts_with(&prefix))
                .map(|(k, r)| (k.clone(), r.body.clone()))
                .collect();
            let page = max_keys.min(state.page_size).max(1);
            let slice: Vec<_> = matching.iter().skip(start).take(page).collect();
            let next = start + slice.len();
            let truncated = next < matching.len();
            let mut out = String::from(
                r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Name>bucket</Name>"#,
            );
            out.push_str(&format!(
                "<Prefix>{}</Prefix><KeyCount>{}</KeyCount><MaxKeys>{max_keys}</MaxKeys><IsTruncated>{truncated}</IsTruncated>",
                xml_escape(&prefix),
                slice.len()
            ));
            for (key, body) in slice {
                out.push_str(&format!(
                    "<Contents><Key>{}</Key><LastModified>2026-01-02T03:04:05.123Z</LastModified><ETag>{}</ETag><Size>{}</Size><StorageClass>STANDARD</StorageClass></Contents>",
                    xml_escape(key),
                    xml_escape(&etag_of(body)),
                    body.len()
                ));
            }
            if truncated {
                out.push_str(&format!("<NextContinuationToken>{next}</NextContinuationToken>"));
            }
            out.push_str("</ListBucketResult>");
            xml(out)
        }
        ("PUT", false) if query.contains_key("partNumber") => {
            let upload_id = query.get("uploadId").cloned().unwrap_or_default();
            let part: u32 = query["partNumber"].parse().unwrap();
            let expected_md5 = {
                use base64::Engine as _;
                base64::engine::general_purpose::STANDARD.encode(md5_digest(&body))
            };
            if header("content-md5") != Some(expected_md5) {
                return respond(StatusCode::BAD_REQUEST, vec![], b"BadDigest".to_vec());
            }
            let Some(upload) = state.uploads.get_mut(&upload_id) else {
                return respond(StatusCode::NOT_FOUND, vec![], vec![]);
            };
            upload.2.insert(part, body.to_vec());
            respond(
                StatusCode::OK,
                vec![("etag".into(), format!("\"part-{part}\""))],
                vec![],
            )
        }
        ("PUT", false) => {
            let record = StoredRecord {
                body: body.to_vec(),
                content_type: header("content-type"),
                cache_control: header("cache-control"),
                meta_sha256: header("x-amz-meta-wellfriend-sha256"),
            };
            let etag = etag_of(&record.body);
            state.objects.insert(key, record);
            respond(StatusCode::OK, vec![("etag".into(), etag)], vec![])
        }
        ("HEAD", false) => match state.objects.get(&key) {
            Some(record) => {
                let mut response = respond(StatusCode::OK, object_headers(record), vec![]);
                *response.body_mut() = axum::body::Body::empty();
                response
            }
            None => respond(StatusCode::NOT_FOUND, vec![], vec![]),
        },
        ("GET", false) => match state.objects.get(&key) {
            Some(record) => respond(StatusCode::OK, object_headers(record), record.body.clone()),
            None => respond(
                StatusCode::NOT_FOUND,
                vec![("content-type".into(), "application/xml".into())],
                b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>NoSuchKey</Code><Message>missing</Message></Error>".to_vec(),
            ),
        },
        ("DELETE", false) if query.contains_key("uploadId") => {
            state.uploads.remove(&query["uploadId"]);
            respond(StatusCode::NO_CONTENT, vec![], vec![])
        }
        ("DELETE", false) => {
            state.objects.remove(&key);
            respond(StatusCode::NO_CONTENT, vec![], vec![])
        }
        ("POST", false) if query.contains_key("uploads") => {
            let upload_id = format!("upload-{}", state.uploads.len() + 1);
            state.uploads.insert(
                upload_id.clone(),
                (
                    key.clone(),
                    StoredRecord {
                        body: vec![],
                        content_type: header("content-type"),
                        cache_control: header("cache-control"),
                        meta_sha256: None,
                    },
                    BTreeMap::new(),
                ),
            );
            xml(format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><InitiateMultipartUploadResult><Bucket>bucket</Bucket><Key>{}</Key><UploadId>{upload_id}</UploadId></InitiateMultipartUploadResult>",
                xml_escape(&key)
            ))
        }
        ("POST", false) if query.contains_key("uploadId") => {
            let Some((upload_key, mut record, parts)) = state.uploads.remove(&query["uploadId"]) else {
                return respond(StatusCode::NOT_FOUND, vec![], vec![]);
            };
            let request = String::from_utf8_lossy(&body).into_owned();
            let mut numbers = Vec::new();
            for piece in request.split("<PartNumber>").skip(1) {
                numbers.push(piece.split('<').next().unwrap().parse::<u32>().unwrap());
            }
            record.body = numbers
                .iter()
                .flat_map(|n| parts.get(n).cloned().unwrap_or_default())
                .collect();
            let etag = etag_of(&record.body);
            state.objects.insert(upload_key.clone(), record);
            xml(format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><CompleteMultipartUploadResult><Bucket>bucket</Bucket><Key>{}</Key><ETag>{}</ETag></CompleteMultipartUploadResult>",
                xml_escape(&upload_key),
                xml_escape(&etag)
            ))
        }
        _ => respond(StatusCode::METHOD_NOT_ALLOWED, vec![], vec![]),
    }
}

fn md5_digest(body: &[u8]) -> Vec<u8> {
    use md5::Digest as _;
    md5::Md5::digest(body).to_vec()
}

async fn start_fake() -> (String, Shared) {
    let state: Shared = Arc::new(Mutex::new(FakeState {
        page_size: 1000,
        ..Default::default()
    }));
    let app = axum::Router::new()
        .fallback(fake_s3)
        .with_state(Arc::clone(&state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://127.0.0.1:{}", address.port()), state)
}

fn minio_storage(endpoint: &str) -> S3ObjectStorage {
    let endpoint = endpoint.to_owned();
    let config = ObjectStorageConfig::from_environment(move |name| {
        Some(
            match name {
                "WELLFRIEND_OBJECT_STORAGE_PROVIDER" => "s3_compatible",
                "WELLFRIEND_OBJECT_STORAGE_ENDPOINT" => endpoint.as_str(),
                "WELLFRIEND_OBJECT_STORAGE_REGION" => "us-east-1",
                "WELLFRIEND_OBJECT_STORAGE_BUCKET" => "bucket",
                "WELLFRIEND_OBJECT_STORAGE_ACCESS_KEY_ID" => "writer",
                "WELLFRIEND_OBJECT_STORAGE_SECRET_ACCESS_KEY" => "write-secret",
                "WELLFRIEND_OBJECT_STORAGE_READ_ONLY_ACCESS_KEY_ID" => "reader",
                "WELLFRIEND_OBJECT_STORAGE_READ_ONLY_SECRET_ACCESS_KEY" => "read-secret",
                "WELLFRIEND_OBJECT_STORAGE_CREDENTIAL_REVISION" => "rev",
                "WELLFRIEND_OBJECT_STORAGE_PREFIX" => "wellfriend",
                "WELLFRIEND_OBJECT_STORAGE_PRESIGN_TTL_SECONDS" => "120",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .unwrap();
    S3ObjectStorage::new(&config).unwrap()
}

fn sha_hex(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

#[tokio::test]
async fn object_operations_over_the_sdk() {
    let (endpoint, state) = start_fake().await;
    let store = minio_storage(&endpoint);
    assert!(store.presigned_urls());

    let written = store
        .put_object(PutObject {
            key: "docs/a b.pdf".into(),
            body: Bytes::from_static(b"%PDF"),
            content_type: "application/pdf".into(),
            cache_control: Some("no-store".into()),
        })
        .await
        .unwrap();
    assert_eq!(written.key, "docs/a b.pdf");
    assert_eq!(written.size, 4);
    assert_eq!(written.sha256.as_deref(), Some(sha_hex(b"%PDF").as_str()));
    assert_eq!(written.content_type.as_deref(), Some("application/pdf"));
    assert_eq!(
        written.etag,
        Some(etag_of(b"%PDF").trim_matches('"').to_owned())
    );
    assert_eq!(
        written.last_modified.unwrap().to_string(),
        "2026-01-02 03:04:05"
    );
    {
        let state = state.lock().unwrap();
        let put = &state.requests[0];
        assert_eq!(put.method, "PUT");
        assert_eq!(
            put.path, "/bucket/wellfriend/docs/a b.pdf",
            "path-style, prefixed"
        );
        assert_eq!(put.credential(), "writer");
        assert_eq!(
            put.header("content-type").as_deref(),
            Some("application/pdf")
        );
        assert_eq!(put.header("cache-control").as_deref(), Some("no-store"));
        assert_eq!(
            put.header("x-amz-checksum-sha256").as_deref(),
            Some("MV1Cm3cUzttq0ErDEkAUUldpJjBFfzyIJTxb7OrHYCc=")
        );
        assert_eq!(
            put.header("x-amz-meta-wellfriend-sha256"),
            Some(sha_hex(b"%PDF"))
        );
        let head = &state.requests[1];
        assert_eq!(head.method, "HEAD");
        assert_eq!(
            head.credential(),
            "reader",
            "reads use the read-only identity"
        );
    }

    let read = store.get_object("docs/a b.pdf").await.unwrap();
    assert_eq!(&read.body[..], b"%PDF");
    assert_eq!(read.metadata.sha256, written.sha256);
    assert_eq!(
        state.lock().unwrap().requests.last().unwrap().credential(),
        "reader"
    );

    assert!(store.head_object("docs/missing").await.unwrap().is_none());
    assert!(matches!(
        store.get_object("docs/missing").await,
        Err(StorageError::Unavailable(_))
    ));

    // Tampered bytes under a recorded checksum are refused.
    state
        .lock()
        .unwrap()
        .objects
        .get_mut("wellfriend/docs/a b.pdf")
        .unwrap()
        .body = b"%PDX".to_vec();
    assert!(matches!(
        store.get_object("docs/a b.pdf").await,
        Err(StorageError::Checksum)
    ));
    // Without a recorded checksum the calculated one is reported.
    {
        let mut state = state.lock().unwrap();
        let record = state.objects.get_mut("wellfriend/docs/a b.pdf").unwrap();
        record.body = b"%PDF".to_vec();
        record.meta_sha256 = None;
        record.content_type = None;
    }
    let unverified = store.get_object("docs/a b.pdf").await.unwrap();
    assert_eq!(unverified.metadata.sha256, Some(sha_hex(b"%PDF")));
    assert_eq!(unverified.metadata.content_type, None);

    // Copy is a verified read + write; content type falls back.
    let copied = store
        .copy_object("docs/a b.pdf", "copies/a.pdf")
        .await
        .unwrap();
    assert_eq!(
        copied.content_type.as_deref(),
        Some("application/octet-stream")
    );
    {
        let state = state.lock().unwrap();
        let record = &state.objects["wellfriend/copies/a.pdf"];
        assert_eq!(record.cache_control, None);
        assert_eq!(record.meta_sha256, Some(sha_hex(b"%PDF")));
    }

    store.delete_object("copies/a.pdf").await.unwrap();
    assert!(store.head_object("copies/a.pdf").await.unwrap().is_none());
    let delete = state
        .lock()
        .unwrap()
        .requests
        .iter()
        .find(|r| r.method == "DELETE")
        .cloned()
        .unwrap();
    assert_eq!(delete.credential(), "writer");

    for bad in ["../x", "/x", "a//b", "a\\b"] {
        assert!(matches!(
            store.get_object(bad).await,
            Err(StorageError::InvalidKey)
        ));
    }
}

/// A read that may miss (a checkpoint, a cached page image) is one GET: a
/// missing object is that GET's own 404 (`NoSuchKey`), answered as `None`,
/// so no HEAD goes first. A present object is verified like `get_object`.
#[tokio::test]
async fn an_optional_read_is_one_get_and_a_missing_object_is_none() {
    let (endpoint, state) = start_fake().await;
    let store = minio_storage(&endpoint);
    store
        .put_object(PutObject {
            key: "stages/1/intake".into(),
            body: Bytes::from_static(b"unit"),
            content_type: "application/octet-stream".into(),
            cache_control: None,
        })
        .await
        .unwrap();
    let methods = |from: usize| -> Vec<String> {
        state.lock().unwrap().requests[from..]
            .iter()
            .map(|r| r.method.clone())
            .collect()
    };

    let before = state.lock().unwrap().requests.len();
    assert!(
        store
            .get_object_optional("stages/1/missing")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(methods(before), ["GET"], "one request for a miss");

    let before = state.lock().unwrap().requests.len();
    let found = store
        .get_object_optional("stages/1/intake")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&found.body[..], b"unit");
    assert_eq!(found.metadata.sha256, Some(sha_hex(b"unit")));
    assert_eq!(methods(before), ["GET"], "one request for a hit");
    assert_eq!(
        state.lock().unwrap().requests.last().unwrap().credential(),
        "reader"
    );

    // `get_object` keeps its contract: a missing object is an error.
    assert!(matches!(
        store.get_object("stages/1/missing").await,
        Err(StorageError::Unavailable(_))
    ));
    // Tampered bytes are still refused, never read as a miss.
    state
        .lock()
        .unwrap()
        .objects
        .get_mut("wellfriend/stages/1/intake")
        .unwrap()
        .body = b"tamp".to_vec();
    assert!(matches!(
        store.get_object_optional("stages/1/intake").await,
        Err(StorageError::Checksum)
    ));
    assert!(matches!(
        store.get_object_optional("../escape").await,
        Err(StorageError::InvalidKey)
    ));
}

#[tokio::test]
async fn list_paginates_with_limit_arithmetic() {
    let (endpoint, state) = start_fake().await;
    let store = minio_storage(&endpoint);
    for key in ["a/1", "a/2", "a/3", "a/4", "b/1"] {
        store
            .put_object(PutObject {
                key: key.into(),
                body: Bytes::from_static(b"x"),
                content_type: "text/plain".into(),
                cache_control: None,
            })
            .await
            .unwrap();
    }
    state.lock().unwrap().page_size = 2;
    state.lock().unwrap().requests.clear();

    let all = store.list_objects(Some("a"), None).await.unwrap();
    assert_eq!(
        all.objects
            .iter()
            .map(|o| o.key.as_str())
            .collect::<Vec<_>>(),
        ["a/1", "a/2", "a/3", "a/4"]
    );
    assert!(!all.truncated);
    assert_eq!(all.objects[0].content_type, None);
    assert_eq!(all.objects[0].sha256, None);
    assert_eq!(all.objects[0].size, 1);
    assert_eq!(
        all.objects[0].last_modified.unwrap().to_string(),
        "2026-01-02 03:04:05.123"
    );
    {
        let state = state.lock().unwrap();
        let lists: Vec<_> = state.requests.iter().collect();
        assert_eq!(lists.len(), 2);
        assert_eq!(lists[0].query["prefix"], "wellfriend/a/");
        assert_eq!(lists[0].query["max-keys"], "1000");
        assert_eq!(lists[1].query["continuation-token"], "2");
        assert!(lists.iter().all(|r| r.credential() == "reader"));
    }

    state.lock().unwrap().requests.clear();
    let limited = store.list_objects(None, Some(3)).await.unwrap();
    assert_eq!(limited.objects.len(), 3);
    assert!(limited.truncated);
    let max_keys: Vec<_> = state
        .lock()
        .unwrap()
        .requests
        .iter()
        .map(|r| r.query["max-keys"].clone())
        .collect();
    assert_eq!(max_keys, ["3", "1"]);

    let exact = store.list_objects(Some("b"), Some(1)).await.unwrap();
    assert!(exact.truncated, "objects.length >= limit marks truncation");
    assert!(store.list_objects(None, Some(0)).await.is_err());
    assert!(store.list_objects(None, Some(10_001)).await.is_err());
}

#[tokio::test]
async fn multipart_round_trip_sorts_parts_and_sends_md5() {
    let (endpoint, state) = start_fake().await;
    let store = minio_storage(&endpoint);
    let upload = store
        .create_multipart_upload("big.bin", "application/zip", Some("private"))
        .await
        .unwrap();
    assert_eq!(upload.upload_id, "upload-1");
    let two = store
        .upload_part(&upload, 2, Bytes::from_static(b"world"))
        .await
        .unwrap();
    let one = store
        .upload_part(&upload, 1, Bytes::from_static(b"hello "))
        .await
        .unwrap();
    // The part ETag is returned verbatim (quotes kept), as in TypeScript.
    assert_eq!(one.etag, "\"part-1\"");
    assert!(
        store
            .upload_part(&upload, 10_001, Bytes::new())
            .await
            .is_err()
    );
    assert!(
        store
            .complete_multipart_upload(&upload, &[one.clone(), one.clone()])
            .await
            .is_err()
    );
    assert!(store.complete_multipart_upload(&upload, &[]).await.is_err());
    let completed = store
        .complete_multipart_upload(&upload, &[two, one])
        .await
        .unwrap();
    assert_eq!(completed.size, 11);
    assert_eq!(completed.content_type.as_deref(), Some("application/zip"));
    assert_eq!(
        completed.sha256, None,
        "multipart completion records no checksum"
    );
    {
        let state = state.lock().unwrap();
        assert_eq!(state.objects["wellfriend/big.bin"].body, b"hello world");
        assert_eq!(
            state.objects["wellfriend/big.bin"].cache_control.as_deref(),
            Some("private")
        );
        let complete = state
            .requests
            .iter()
            .find(|r| r.method == "POST" && r.query.contains_key("uploadId"))
            .unwrap();
        assert_eq!(complete.credential(), "writer");
    }

    let aborted = store
        .create_multipart_upload("gone.bin", "text/plain", None)
        .await
        .unwrap();
    store.abort_multipart_upload(&aborted).await.unwrap();
    assert!(state.lock().unwrap().uploads.is_empty());
}

#[tokio::test]
async fn presigned_urls_use_the_right_identity_and_ttl() {
    let (endpoint, _state) = start_fake().await;
    let store = minio_storage(&endpoint);
    let download = store
        .presigned_download_url("docs/a.pdf", None)
        .await
        .unwrap();
    assert!(download.starts_with(&format!("{endpoint}/bucket/wellfriend/docs/a.pdf?")));
    assert!(download.contains("X-Amz-Credential=reader%2F"));
    assert!(download.contains("X-Amz-Expires=120&"));
    assert!(download.contains("x-amz-checksum-mode=ENABLED"));

    let sha = "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let upload = store
        .presigned_upload_url("docs/a.pdf", "application/pdf", sha, Some(900))
        .await
        .unwrap();
    assert!(upload.contains("X-Amz-Credential=writer%2F"));
    assert!(upload.contains("X-Amz-Expires=900&"));
    assert!(
        upload
            .contains("x-amz-checksum-sha256=47DEQpj8HBSa%2B%2FTImW%2B5JCeuQeRkm5NMpJWZG3hSuFU%3D")
    );

    let invalid = |result: Result<String, StorageError>| result.unwrap_err().to_string();
    assert_eq!(
        invalid(store.presigned_download_url("a", Some(0)).await),
        "invalid object storage request: Presigned URL TTL must be between 1 and 900 seconds."
    );
    assert_eq!(
        invalid(
            store
                .presigned_upload_url("a", "x", "not-base64", Some(0))
                .await
        ),
        "invalid object storage request: Presigned upload requires a base64 SHA-256 checksum."
    );
    assert_eq!(
        invalid(store.presigned_upload_url("a", "x", sha, Some(901)).await),
        "invalid object storage request: Presigned URL TTL must be between 1 and 900 seconds."
    );
    assert!(matches!(
        store
            .presigned_upload_url("../a", "x", "bad", Some(0))
            .await,
        Err(StorageError::InvalidKey)
    ));
}
