//! Envelope encryption parity: round trips with the test key service, a
//! TypeScript-produced vector, live TypeScript <-> Rust exchanges, the
//! root-controlled Unix-socket protocol against a scripted fake and against
//! the real Rust key service (crate `wf-envelope-key-service`).

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wf_foundation::envelope::{
    ActorType, EncryptionMode, EnvelopeEncryptionMetadata, EnvelopeKeyService, KeyServiceHealth,
    RootControlledEnvelopeKeyService, RootControlledEnvelopeKeyServiceOptions,
    StorageOperationContext, TestEnvelopeKeyService, UnavailableEnvelopeKeyService,
    decrypt_object_bytes, encrypt_object_bytes, envelope_from_environment,
};

const ROOT_KEY_B64: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

fn root_key() -> Vec<u8> {
    BASE64.decode(ROOT_KEY_B64).unwrap()
}

fn context(request_id: &str) -> StorageOperationContext {
    StorageOperationContext {
        request_id: request_id.into(),
        trace_id: "trace-key-service-test".into(),
        span_id: "span-key-service-test".into(),
        organisation_id: "org-key-service-test".into(),
        workspace_id: "workspace-key-service-test".into(),
        actor_type: ActorType::System,
        actor_id: "system-key-service-test".into(),
        policy_decision_id: None,
        tool_job_id: None,
        dispatch_id: None,
        attempt_id: None,
        document_id: Some(Some("document-key-service-test".into())),
        version_id: Some(Some("version-key-service-test".into())),
        backend_id: None,
        extra: Default::default(),
    }
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn test_service() -> TestEnvelopeKeyService {
    TestEnvelopeKeyService::with_environment(&root_key(), true, false).unwrap()
}

#[test]
fn context_serialises_absent_and_null_distinctly() {
    let mut ctx = context("r");
    ctx.tool_job_id = Some(None);
    ctx.extra.insert("custom".into(), json!(1));
    let value = serde_json::to_value(&ctx).unwrap();
    assert_eq!(
        serde_json::to_string(&value).unwrap(),
        r#"{"requestId":"r","traceId":"trace-key-service-test","spanId":"span-key-service-test","organisationId":"org-key-service-test","workspaceId":"workspace-key-service-test","actorType":"system","actorId":"system-key-service-test","policyDecisionId":null,"toolJobId":null,"documentId":"document-key-service-test","versionId":"version-key-service-test","custom":1}"#
    );
    let back: StorageOperationContext = serde_json::from_value(value).unwrap();
    assert_eq!(back, ctx);
    assert_eq!(back.dispatch_id, None);
}

#[tokio::test]
async fn test_key_service_round_trip_and_failures() {
    let service = test_service();
    let ctx = context("req-1");
    let plaintext = b"sensitive object bytes";

    let plain = encrypt_object_bytes(plaintext, false, &ctx, None)
        .await
        .unwrap();
    assert_eq!(plain.encryption_mode, EncryptionMode::None);
    assert_eq!(plain.stored_bytes, plaintext);
    assert_eq!(plain.plaintext_sha256, sha(plaintext));
    assert_eq!(plain.ciphertext_sha256, plain.plaintext_sha256);
    assert!(plain.metadata.is_none() && plain.wrapped_key_base64.is_none());

    let encrypted = encrypt_object_bytes(plaintext, true, &ctx, Some(&service))
        .await
        .unwrap();
    assert_eq!(encrypted.encryption_mode, EncryptionMode::Envelope);
    assert_eq!(encrypted.stored_bytes.len(), plaintext.len());
    assert_ne!(encrypted.stored_bytes, plaintext);
    assert_eq!(encrypted.ciphertext_sha256, sha(&encrypted.stored_bytes));
    let metadata = encrypted.metadata.clone().unwrap();
    assert_eq!(metadata.algorithm, "AES-256-GCM");
    assert_eq!(metadata.version, 1);
    assert_eq!(BASE64.decode(&metadata.iv_base64).unwrap().len(), 12);
    assert_eq!(BASE64.decode(&metadata.auth_tag_base64).unwrap().len(), 16);
    assert!(metadata.key_reference.starts_with("test-root-key:r1:"));
    assert_eq!(
        BASE64
            .decode(encrypted.wrapped_key_base64.as_ref().unwrap())
            .unwrap()
            .len(),
        32
    );
    let metadata_json = serde_json::to_string(&metadata).unwrap();
    assert!(metadata_json.starts_with(
        r#"{"algorithm":"AES-256-GCM","version":1,"keyReference":"test-root-key:r1:"#
    ));
    assert!(
        metadata_json.contains(r#","ivBase64":"#) && metadata_json.contains(r#","authTagBase64":"#)
    );

    let decrypt = |stored: Vec<u8>,
                   expected: String,
                   metadata: Option<EnvelopeEncryptionMetadata>,
                   wrapped: Option<String>| {
        let service = &service;
        let ctx = &ctx;
        async move {
            decrypt_object_bytes(
                &stored,
                &expected,
                metadata.as_ref(),
                wrapped.as_deref(),
                ctx,
                Some(service as &dyn EnvelopeKeyService),
            )
            .await
            .map_err(|e| e.0)
        }
    };
    assert_eq!(
        decrypt(
            encrypted.stored_bytes.clone(),
            encrypted.plaintext_sha256.clone(),
            Some(metadata.clone()),
            encrypted.wrapped_key_base64.clone()
        )
        .await
        .unwrap(),
        plaintext
    );

    // Key rotation keeps old revisions readable and wraps with the new one.
    service.rotate_root_key_for_fixture(&[7u8; 32]).unwrap();
    assert_eq!(
        service
            .rotate_root_key_for_fixture(&[7u8; 31])
            .unwrap_err()
            .0,
        "Root key must be 32 bytes."
    );
    let rotated = encrypt_object_bytes(plaintext, true, &ctx, Some(&service))
        .await
        .unwrap();
    assert!(
        rotated
            .metadata
            .as_ref()
            .unwrap()
            .key_reference
            .starts_with("test-root-key:r2:")
    );
    assert!(
        decrypt(
            encrypted.stored_bytes.clone(),
            encrypted.plaintext_sha256.clone(),
            Some(metadata.clone()),
            encrypted.wrapped_key_base64.clone()
        )
        .await
        .is_ok()
    );

    let mut tampered = encrypted.stored_bytes.clone();
    tampered[0] ^= 1;
    assert_eq!(
        decrypt(
            tampered,
            encrypted.plaintext_sha256.clone(),
            Some(metadata.clone()),
            encrypted.wrapped_key_base64.clone()
        )
        .await
        .unwrap_err(),
        "Unsupported state or unable to authenticate data"
    );
    assert_eq!(
        decrypt(
            encrypted.stored_bytes.clone(),
            sha(b"other"),
            Some(metadata.clone()),
            encrypted.wrapped_key_base64.clone()
        )
        .await
        .unwrap_err(),
        "Decrypted object checksum verification failed."
    );
    for wrapped in [None, Some(String::new())] {
        assert_eq!(
            decrypt(
                encrypted.stored_bytes.clone(),
                encrypted.plaintext_sha256.clone(),
                Some(metadata.clone()),
                wrapped
            )
            .await
            .unwrap_err(),
            "Sensitive object encryption key service is unavailable."
        );
    }
    let mut bad_reference = metadata.clone();
    bad_reference.key_reference = "test-root-key:r9:AAAA:AAAA".into();
    assert_eq!(
        decrypt(
            encrypted.stored_bytes.clone(),
            encrypted.plaintext_sha256.clone(),
            Some(bad_reference.clone()),
            encrypted.wrapped_key_base64.clone()
        )
        .await
        .unwrap_err(),
        "Envelope root-key revision is unavailable."
    );
    bad_reference.key_reference = "root-controlled:r1:00".into();
    assert_eq!(
        decrypt(
            encrypted.stored_bytes.clone(),
            encrypted.plaintext_sha256.clone(),
            Some(bad_reference),
            encrypted.wrapped_key_base64.clone()
        )
        .await
        .unwrap_err(),
        "Envelope key reference is invalid."
    );

    // Plaintext records verify their checksum only.
    assert_eq!(
        decrypt(plaintext.to_vec(), sha(plaintext), None, None)
            .await
            .unwrap(),
        plaintext
    );
    assert_eq!(
        decrypt(plaintext.to_vec(), sha(b"x"), None, None)
            .await
            .unwrap_err(),
        "Stored plaintext checksum verification failed."
    );
}

#[tokio::test]
async fn unconfigured_and_production_refusals() {
    let ctx = context("req");
    assert_eq!(
        encrypt_object_bytes(b"x", true, &ctx, None)
            .await
            .unwrap_err()
            .0,
        "Sensitive object encryption key service is unavailable."
    );
    let unavailable = UnavailableEnvelopeKeyService;
    assert_eq!(unavailable.provider(), "unconfigured");
    assert_eq!(unavailable.health().await, KeyServiceHealth::Unavailable);
    assert_eq!(
        unavailable
            .wrap_data_key(&[0; 32], &ctx)
            .await
            .unwrap_err()
            .0,
        "Sensitive object encryption key service is unavailable."
    );
    assert_eq!(
        unavailable
            .unwrap_data_key("x", &[], &ctx)
            .await
            .unwrap_err()
            .0,
        "Sensitive object encryption key service is unavailable."
    );
    let refused = |r: Result<TestEnvelopeKeyService, _>| r.unwrap_err();
    assert_eq!(
        refused(TestEnvelopeKeyService::with_environment(
            &root_key(),
            true,
            true
        ))
        .0,
        "The test envelope key service cannot run in production."
    );
    assert_eq!(
        refused(TestEnvelopeKeyService::with_environment(
            &root_key(),
            false,
            false
        ))
        .0,
        "The test envelope key service cannot run in production."
    );
    assert_eq!(
        refused(TestEnvelopeKeyService::with_environment(
            &[0; 16], true, false
        ))
        .0,
        "The test envelope root key must be exactly 32 bytes."
    );
    let service = test_service();
    assert_eq!(service.provider(), "test-root-key");
    assert_eq!(service.health().await, KeyServiceHealth::Healthy);
}

/// Produced by the TypeScript `encryptObjectBytes` with
/// `new TestEnvelopeKeyService(ROOT_KEY, { allowUnsafeTestFixture: true })`.
#[tokio::test]
async fn decrypts_a_typescript_vector() {
    let metadata: EnvelopeEncryptionMetadata = serde_json::from_str(
        r#"{"algorithm":"AES-256-GCM","version":1,"keyReference":"test-root-key:r1:QEzU2fkw7L0R0KzY:4AxrVe6Xhh26F/glgPyKBQ==","ivBase64":"Z1UqqEaUhdtmd81w","authTagBase64":"fvJl03kdoupH3iWPjQQdZA=="}"#,
    )
    .unwrap();
    let stored = BASE64.decode("ToiDP/c=").unwrap();
    assert_eq!(
        sha(&stored),
        "c54a541555c7d7d26d2a793f4317985955f790d613502591c86a423cb69ac476"
    );
    let plaintext = decrypt_object_bytes(
        &stored,
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
        Some(&metadata),
        Some("mwW8zRXhy1FRfq59V7YhSWcxUU65a41NAl2i9ESrEmk="),
        &context("r"),
        Some(&test_service()),
    )
    .await
    .unwrap();
    assert_eq!(plaintext, b"hello");
}

// --- scripted fake key service ---------------------------------------------

/// Serves one connection per scripted reply. `{id}` in a reply is replaced by
/// the request id; `None` never answers (timeout).
fn scripted(socket: PathBuf, replies: Vec<Option<String>>) -> tokio::task::JoinHandle<Vec<Value>> {
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let mut requests = Vec::new();
        for reply in replies {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = tokio::io::BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let id = request["id"].as_str().unwrap_or_default().to_owned();
            requests.push(request);
            let mut stream = reader.into_inner();
            match reply {
                Some(reply) => {
                    stream
                        .write_all(reply.replace("{id}", &id).as_bytes())
                        .await
                        .unwrap();
                    stream.shutdown().await.unwrap();
                }
                None => {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
        requests
    })
}

fn client(socket: &Path, timeout_ms: u64) -> RootControlledEnvelopeKeyService {
    RootControlledEnvelopeKeyService::new(RootControlledEnvelopeKeyServiceOptions {
        socket_path: socket.to_str().unwrap().to_owned(),
        timeout_ms: Some(timeout_ms),
        allow_unsafe_test_pipe: false,
    })
    .unwrap()
}

#[tokio::test]
async fn root_controlled_protocol_edge_cases() {
    let dir = common::private_dir();
    let socket = dir.path().join("fake.sock");
    let wrapped60 = BASE64.encode([1u8; 60]);
    let key32 = BASE64.encode([2u8; 32]);
    let oversize = format!("{{\"pad\":\"{}\"}}", "x".repeat(40 * 1024));
    let replies = vec![
        Some(r#"{"version":1,"id":"{id}","ok":true,"result":{"provider":"root-controlled-unix-v1","activeRevision":3}}"#.to_owned()),
        Some(r#"{"version":1,"id":"{id}","ok":true,"result":{"provider":"other","activeRevision":3}}"#.to_owned()),
        Some(r#"{"version":1,"id":"{id}","ok":true,"result":{"provider":"root-controlled-unix-v1","activeRevision":"3"}}"#.to_owned()),
        Some(r#"{"version":1,"id":"{id}","ok":true,"result":{"provider":"root-controlled-unix-v1","activeRevision":0}}"#.to_owned()),
        Some(format!(r#"{{"version":1,"id":"{{id}}","ok":true,"result":{{"keyReference":"root-controlled:r1:{}","wrappedKeyBase64":"{wrapped60}"}}}}"#, "a".repeat(64))),
        Some(format!(r#"{{"version":1,"id":"{{id}}","ok":true,"result":{{"keyReference":"r","wrappedKeyBase64":"{}"}}}}"#, BASE64.encode([1u8; 59]))),
        Some(r#"{"version":1,"id":"{id}","ok":true,"result":{"keyReference":7,"wrappedKeyBase64":"x"}}"#.to_owned()),
        Some(format!(r#"{{"version":1,"id":"{{id}}","ok":true,"result":{{"dataKeyBase64":"{key32}"}}}}"#)),
        Some(format!(r#"{{"version":1,"id":"{{id}}","ok":true,"result":{{"dataKeyBase64":"{}"}}}}"#, key32.trim_end_matches('='))),
        Some(r#"{"version":1,"id":"{id}","ok":true,"result":{}}"#.to_owned()),
        Some(r#"{"version":1,"id":"{id}","ok":false,"error":{"code":"KEY_CONTEXT_MISMATCH","message":"Envelope key-service operation could not be completed."}}"#.to_owned()),
        Some(r#"{"version":1,"id":"{id}","ok":false}"#.to_owned()),
        Some(r#"{"version":1,"id":"other","ok":true,"result":{}}"#.to_owned()),
        Some(r#"{"version":2,"id":"{id}","ok":true,"result":{}}"#.to_owned()),
        Some(r#"{"version":1,"id":"{id}","ok":true}"#.to_owned()),
        Some(r#"{"version":1,"id":"{id}","ok":true,"result":"text"}"#.to_owned()),
        Some("not json".to_owned()),
        Some("null".to_owned()),
        Some("5".to_owned()),
        Some(oversize),
        None,
    ];
    let server = scripted(socket.clone(), replies);
    let service = client(&socket, 500);
    let ctx = context("req-proto");
    let wrap = || service.wrap_data_key(&[9u8; 32], &ctx);
    let unwrap = || service.unwrap_data_key("root-controlled:r1:ab", &[1u8; 60], &ctx);

    assert_eq!(service.health().await, KeyServiceHealth::Healthy);
    assert_eq!(service.health().await, KeyServiceHealth::Unavailable);
    assert_eq!(service.health().await, KeyServiceHealth::Unavailable);
    assert_eq!(service.health().await, KeyServiceHealth::Unavailable);
    let wrapped = wrap().await.unwrap();
    assert_eq!(wrapped.wrapped_key, vec![1u8; 60]);
    assert_eq!(
        wrap().await.unwrap_err().0,
        "Envelope key-service wrapped key is invalid."
    );
    assert_eq!(
        wrap().await.unwrap_err().0,
        "Envelope key-service wrap result is invalid."
    );
    assert_eq!(&*unwrap().await.unwrap(), &[2u8; 32]);
    assert_eq!(
        unwrap().await.unwrap_err().0,
        "Envelope key-service data key is invalid."
    );
    assert_eq!(
        unwrap().await.unwrap_err().0,
        "Envelope key-service unwrap result is invalid."
    );
    assert_eq!(
        unwrap().await.unwrap_err().0,
        "KEY_CONTEXT_MISMATCH: Envelope key-service operation could not be completed."
    );
    assert_eq!(
        unwrap().await.unwrap_err().0,
        "KEY_SERVICE_ERROR: Envelope key-service operation failed."
    );
    for expected in [
        "Envelope key-service response identity is invalid.",
        "Envelope key-service response identity is invalid.",
        "Envelope key-service result is invalid.",
        "Envelope key-service result is invalid.",
        "Envelope key-service response is invalid.",
        "Envelope key-service response is invalid.",
        "Envelope key-service response identity is invalid.",
        "Envelope key-service response exceeded its limit.",
        "Envelope key service timed out.",
    ] {
        assert_eq!(unwrap().await.unwrap_err().0, expected);
    }
    assert_eq!(
        service.wrap_data_key(&[0; 31], &ctx).await.unwrap_err().0,
        "Envelope data key must be exactly 32 bytes."
    );

    let requests = server.await.unwrap();
    assert_eq!(
        requests[0].as_object().unwrap().keys().collect::<Vec<_>>(),
        ["version", "id", "operation"]
    );
    assert_eq!(requests[0]["operation"], "health");
    assert_eq!(
        requests[4].as_object().unwrap().keys().collect::<Vec<_>>(),
        ["version", "id", "operation", "dataKeyBase64", "context"]
    );
    assert_eq!(requests[4]["dataKeyBase64"], BASE64.encode([9u8; 32]));
    assert_eq!(requests[4]["context"], serde_json::to_value(&ctx).unwrap());
    assert_eq!(
        requests[7].as_object().unwrap().keys().collect::<Vec<_>>(),
        [
            "version",
            "id",
            "operation",
            "keyReference",
            "wrappedKeyBase64",
            "context"
        ]
    );
    assert!(uuid::Uuid::parse_str(requests[0]["id"].as_str().unwrap()).is_ok());

    // An absent socket is unavailable, not a panic.
    let missing = client(&dir.path().join("missing.sock"), 200);
    assert_eq!(missing.health().await, KeyServiceHealth::Unavailable);
    assert!(missing.wrap_data_key(&[0; 32], &ctx).await.is_err());
}

#[test]
fn root_controlled_options_are_validated() {
    let new = |socket: &str, timeout_ms: Option<u64>| {
        RootControlledEnvelopeKeyService::new(RootControlledEnvelopeKeyServiceOptions {
            socket_path: socket.into(),
            timeout_ms,
            allow_unsafe_test_pipe: false,
        })
        .map(|_| ())
        .map_err(|e| e.0)
    };
    assert_eq!(
        new("", None).unwrap_err(),
        "Envelope key-service socket path is required."
    );
    assert_eq!(
        new("run/service.sock", None).unwrap_err(),
        "Envelope key-service socket path must be absolute."
    );
    for timeout in [99, 10_001] {
        assert_eq!(
            new("/run/s.sock", Some(timeout)).unwrap_err(),
            "Envelope key-service timeout must be between 100 and 10000 milliseconds."
        );
    }
    new("/run/s.sock", None).unwrap();
}

#[test]
fn envelope_configuration_matches_typescript() {
    let cases: Vec<Value> = vec![
        json!({}),
        json!({"WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER": ""}),
        json!({"WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER": " unconfigured "}),
        json!({"WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER": "  "}),
        json!({"WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER": "kms"}),
        json!({"WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER": "root_controlled"}),
        json!({"WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER": "root_controlled", "WELLFRIEND_ENVELOPE_KEY_SERVICE_SOCKET": " "}),
        json!({"WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER": "root_controlled", "WELLFRIEND_ENVELOPE_KEY_SERVICE_SOCKET": "relative.sock"}),
        json!({"WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER": "root_controlled", "WELLFRIEND_ENVELOPE_KEY_SERVICE_SOCKET": " /run/k.sock "}),
        json!({"WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER": "root_controlled", "WELLFRIEND_ENVELOPE_KEY_SERVICE_SOCKET": "/run/k.sock", "WELLFRIEND_ENVELOPE_KEY_SERVICE_TIMEOUT_MS": "99"}),
        json!({"WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER": "root_controlled", "WELLFRIEND_ENVELOPE_KEY_SERVICE_SOCKET": "/run/k.sock", "WELLFRIEND_ENVELOPE_KEY_SERVICE_TIMEOUT_MS": "0x3e8"}),
        json!({"WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER": "root_controlled", "WELLFRIEND_ENVELOPE_KEY_SERVICE_SOCKET": "/run/k.sock", "WELLFRIEND_ENVELOPE_KEY_SERVICE_TIMEOUT_MS": "1e4"}),
        json!({"WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER": "root_controlled", "WELLFRIEND_ENVELOPE_KEY_SERVICE_SOCKET": "/run/k.sock", "WELLFRIEND_ENVELOPE_KEY_SERVICE_TIMEOUT_MS": "500ms"}),
        json!({"WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER": "root_controlled", "WELLFRIEND_ENVELOPE_KEY_SERVICE_SOCKET": "/run/k.sock", "WELLFRIEND_ENVELOPE_KEY_SERVICE_TIMEOUT_MS": "  "}),
        json!({"WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER": "root_controlled", "WELLFRIEND_ENVELOPE_KEY_SERVICE_SOCKET": "/run/k.sock", "WELLFRIEND_ENVELOPE_KEY_SERVICE_TIMEOUT_MS": "150.0"}),
    ];
    let rust: Vec<Value> = cases
        .iter()
        .map(|case| {
            match envelope_from_environment(|name| {
                case.get(name).and_then(Value::as_str).map(str::to_owned)
            }) {
                Ok(service) => json!({ "provider": service.provider() }),
                Err(error) => json!({ "error": error.0 }),
            }
        })
        .collect();
    assert_eq!(rust[0], json!({"provider": "unconfigured"}));
    assert_eq!(
        rust[4],
        json!({"error": "WELLFRIEND_ENVELOPE_KEY_SERVICE_PROVIDER must be unconfigured or root_controlled."})
    );
    assert_eq!(
        rust[5],
        json!({"error": "WELLFRIEND_ENVELOPE_KEY_SERVICE_SOCKET is required."})
    );
    assert_eq!(rust[8], json!({"provider": "root-controlled-unix-v1"}));
    assert_eq!(
        rust[9],
        json!({"error": "WELLFRIEND_ENVELOPE_KEY_SERVICE_TIMEOUT_MS must be between 100 and 10000."})
    );
    let Some(expected) = common::ts_oracle("envelope-config", &json!({ "cases": cases })) else {
        return;
    };
    assert_eq!(json!(rust), expected["results"]);
}

// --- the real Rust key service -----------------------------------------------

/// `wellfriend-envelope-key-service` (crate wf-envelope-key-service, the
/// production key service) serving a private key directory in unsafe test
/// mode on a real Unix socket.
struct RealKeyService {
    stop: wf_envelope_key_service::server::StopHandle,
    thread: Option<std::thread::JoinHandle<()>>,
    socket: PathBuf,
    keys: PathBuf,
    _dir: tempfile::TempDir,
}

impl Drop for RealKeyService {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn write_revision(keys: &Path, revision: u32, key: &[u8; 32]) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(
        keys.join(format!("r{revision}.key")),
        format!("{}\n", BASE64.encode(key)),
    )
    .unwrap();
    let current = keys.join("current");
    if current.exists() {
        std::fs::set_permissions(&current, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    std::fs::write(&current, format!("{revision}\n")).unwrap();
    std::fs::set_permissions(&current, std::fs::Permissions::from_mode(0o400)).unwrap();
}

/// Starts the production key service (`wf_envelope_key_service::server`) on
/// a fresh key directory with revision 1, in unsafe test mode.
fn start_key_service() -> RealKeyService {
    use wf_envelope_key_service::server::{self, StopHandle};
    use wf_envelope_key_service::{Options, Service};
    let dir = common::private_dir();
    let keys = dir.path().join("keys");
    std::fs::create_dir(&keys).unwrap();
    write_revision(&keys, 1, &[0x11; 32]);
    std::fs::create_dir(dir.path().join("run")).unwrap();
    let socket = dir.path().join("run/service.sock");
    let service = Service::new(Options {
        key_directory: keys.clone(),
        unsafe_test_mode: true,
        environment: "test".into(),
    })
    .expect("key service options");
    let listener = server::listen(&socket, true).expect("key service socket");
    let stop = StopHandle::new();
    let thread = {
        let (stop, socket) = (stop.clone(), socket.clone());
        std::thread::spawn(move || {
            server::serve(std::sync::Arc::new(service), listener, &socket, &stop)
                .expect("key service stopped cleanly");
        })
    };
    RealKeyService {
        stop,
        thread: Some(thread),
        socket,
        keys,
        _dir: dir,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_key_service_wraps_rotates_and_binds_context() {
    let real = start_key_service();
    let service = client(&real.socket, 2_000);
    assert_eq!(service.provider(), "root-controlled-unix-v1");
    assert_eq!(service.health().await, KeyServiceHealth::Healthy);

    let ctx = context("req-real");
    let plaintext = b"root-controlled envelope round trip";
    let v1 = encrypt_object_bytes(plaintext, true, &ctx, Some(&service))
        .await
        .unwrap();
    let reference = &v1.metadata.as_ref().unwrap().key_reference;
    let digest = reference.strip_prefix("root-controlled:r1:").unwrap();
    assert_eq!(digest.len(), 64);
    assert_eq!(
        BASE64
            .decode(v1.wrapped_key_base64.as_ref().unwrap())
            .unwrap()
            .len(),
        60
    );
    let decrypt = |encrypted: &wf_foundation::envelope::EncryptedObjectBytes,
                   ctx: &StorageOperationContext| {
        let encrypted = encrypted.clone();
        let ctx = ctx.clone();
        let service = service.clone();
        async move {
            decrypt_object_bytes(
                &encrypted.stored_bytes,
                &encrypted.plaintext_sha256,
                encrypted.metadata.as_ref(),
                encrypted.wrapped_key_base64.as_deref(),
                &ctx,
                Some(&service),
            )
            .await
            .map_err(|e| e.0)
        }
    };
    assert_eq!(decrypt(&v1, &ctx).await.unwrap(), plaintext);

    // The digest binds the context: same context, same digest.
    let again = service.wrap_data_key(&[5u8; 32], &ctx).await.unwrap();
    assert_eq!(again.key_reference, *reference);
    // A different tenant context is refused.
    let mut other = ctx.clone();
    other.organisation_id = "org-other".into();
    assert_eq!(
        decrypt(&v1, &other).await.unwrap_err(),
        "KEY_CONTEXT_MISMATCH: Envelope key-service operation could not be completed."
    );
    // Absent vs null optional properties are different contexts.
    let mut nulled = ctx.clone();
    nulled.tool_job_id = Some(None);
    assert!(decrypt(&v1, &nulled).await.is_err());

    // Rotation: new wraps use r2, r1 objects stay readable.
    write_revision(&real.keys, 2, &[0x22; 32]);
    let v2 = encrypt_object_bytes(plaintext, true, &ctx, Some(&service))
        .await
        .unwrap();
    assert!(
        v2.metadata
            .as_ref()
            .unwrap()
            .key_reference
            .starts_with("root-controlled:r2:")
    );
    assert_eq!(decrypt(&v1, &ctx).await.unwrap(), plaintext);
    assert_eq!(decrypt(&v2, &ctx).await.unwrap(), plaintext);

    // A wrapped key from another revision fails authentication.
    let mut forged = v2.clone();
    forged.metadata.as_mut().unwrap().key_reference = reference.clone();
    assert_eq!(
        decrypt(&forged, &ctx).await.unwrap_err(),
        "UNWRAP_FAILED: Envelope key-service operation could not be completed."
    );

    // Concurrency: independent connections.
    let handles: Vec<_> = (0..16)
        .map(|index| {
            let service = service.clone();
            let mut ctx = ctx.clone();
            ctx.request_id = format!("req-concurrent-{index}");
            tokio::spawn(async move {
                let bytes = format!("concurrent {index}").into_bytes();
                let encrypted = encrypt_object_bytes(&bytes, true, &ctx, Some(&service))
                    .await
                    .unwrap();
                let back = decrypt_object_bytes(
                    &encrypted.stored_bytes,
                    &encrypted.plaintext_sha256,
                    encrypted.metadata.as_ref(),
                    encrypted.wrapped_key_base64.as_deref(),
                    &ctx,
                    Some(&service),
                )
                .await
                .unwrap();
                assert_eq!(back, bytes);
                encrypted.metadata.unwrap().key_reference
            })
        })
        .collect();
    let mut references = std::collections::HashSet::new();
    for handle in handles {
        references.insert(handle.await.unwrap());
    }
    assert_eq!(references.len(), 16, "each context has its own digest");
    // QF-5222: the cross-language round trip through the TypeScript client
    // ended with the TypeScript backend.
}

/// Domain crates hand the key service the context they hold (a persisted
/// `keyContext` may lack optional or carry unknown properties); the
/// root-controlled client forwards it unchanged, as TypeScript does, while
/// services that need a typed context refuse a malformed one.
#[tokio::test]
async fn json_contexts_are_forwarded_unchanged() {
    let dir = common::private_dir();
    let socket = dir.path().join("json.sock");
    let wrapped60 = BASE64.encode([1u8; 60]);
    let key32 = BASE64.encode([2u8; 32]);
    let replies = vec![
        Some(format!(
            r#"{{"version":1,"id":"{{id}}","ok":true,"result":{{"keyReference":"root-controlled:r1:{}","wrappedKeyBase64":"{wrapped60}"}}}}"#,
            "a".repeat(64)
        )),
        Some(format!(
            r#"{{"version":1,"id":"{{id}}","ok":true,"result":{{"dataKeyBase64":"{key32}"}}}}"#
        )),
    ];
    let server = scripted(socket.clone(), replies);
    let service = client(&socket, 500);
    // No `policyDecisionId`, an unknown property and a numeric value: a typed
    // round trip would add `"policyDecisionId":null` and change the digest.
    let persisted = json!({
        "requestId": "req-json",
        "organisationId": "org_1",
        "legacyMarker": 3,
        "actorType": "user",
    });
    let wrapped = service
        .wrap_data_key_json(&[9u8; 32], &persisted)
        .await
        .unwrap();
    assert_eq!(wrapped.wrapped_key, vec![1u8; 60]);
    let key = service
        .unwrap_data_key_json(&wrapped.key_reference, &wrapped.wrapped_key, &persisted)
        .await
        .unwrap();
    assert_eq!(&*key, &[2u8; 32]);
    let requests = server.await.unwrap();
    assert_eq!(requests[0]["context"], persisted);
    assert_eq!(requests[1]["context"], persisted);
    assert_eq!(requests[0]["operation"], "wrap");
    assert_eq!(requests[1]["operation"], "unwrap");

    let typed = test_service();
    assert_eq!(
        typed
            .wrap_data_key_json(&[9u8; 32], &persisted)
            .await
            .unwrap_err()
            .0,
        "Storage operation context is invalid."
    );
    let well_formed = serde_json::to_value(context("req-typed")).unwrap();
    let wrapped = typed
        .wrap_data_key_json(&[9u8; 32], &well_formed)
        .await
        .unwrap();
    assert_eq!(
        &*typed
            .unwrap_data_key_json(&wrapped.key_reference, &wrapped.wrapped_key, &well_formed)
            .await
            .unwrap(),
        &[9u8; 32]
    );
    assert_eq!(
        UnavailableEnvelopeKeyService
            .wrap_data_key_json(&[9u8; 32], &persisted)
            .await
            .unwrap_err()
            .0,
        "Sensitive object encryption key service is unavailable."
    );
}
