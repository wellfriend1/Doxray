//! Protocol and cryptography of the key service, ported from the reviewed Go
//! service tests. The fixture vectors were produced by the original Node
//! service (`scripts/fixtures/legacy-envelope-key-service.mjs`) with Node's
//! AES-256-GCM.

mod common;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use common::*;
use wf_envelope_key_service::{FAILURE_MESSAGE, MAX_REQUEST_BYTES, Options, Service, json};

#[test]
fn legacy_node_envelope_bytes_remain_readable() {
    let (service, _dir) = fixture_service();
    let response = service.process(&request(
        "unwrap",
        &[
            ("keyReference", jstr(FIXTURE_REFERENCE)),
            ("wrappedKeyBase64", jstr(FIXTURE_WRAPPED)),
            ("context", fixture_context()),
        ],
    ));
    assert!(response.ok(), "{:?}", response.code());
    assert_eq!(response.text("dataKeyBase64"), Some(FIXTURE_DATA_KEY));
}

#[test]
fn produces_identical_legacy_envelope_layout() {
    let (service, _dir) = fixture_service_with_random(fixed_iv);
    let response = service.process(&request(
        "wrap",
        &[
            ("dataKeyBase64", jstr(FIXTURE_DATA_KEY)),
            ("context", fixture_context()),
        ],
    ));
    assert!(response.ok(), "{:?}", response.code());
    assert_eq!(response.text("keyReference"), Some(FIXTURE_REFERENCE));
    assert_eq!(response.text("wrappedKeyBase64"), Some(FIXTURE_WRAPPED));
    // The Node field order and shape.
    let line = String::from_utf8(response.to_json().to_vec()).unwrap();
    assert_eq!(
        line,
        format!(
            r#"{{"version":1,"id":"test-request","ok":true,"result":{{"keyReference":"{FIXTURE_REFERENCE}","wrappedKeyBase64":"{FIXTURE_WRAPPED}"}}}}"#
        )
    );
}

#[test]
fn health_reports_the_active_revision() {
    let (service, _dir) = fixture_service();
    let response = service.process(&request("health", &[]));
    assert_eq!(
        String::from_utf8(response.to_json().to_vec()).unwrap(),
        r#"{"version":1,"id":"test-request","ok":true,"result":{"provider":"root-controlled-unix-v1","activeRevision":1}}"#
    );
}

#[test]
fn lone_surrogate_ids_stay_compatible() {
    let (service, _dir) = fixture_service();
    let response = service.process(br#"{"id":"\ud800","version":1,"operation":"health"}"#);
    assert!(response.ok());
    let line = String::from_utf8(response.to_json().to_vec()).unwrap();
    assert!(line.contains(r#""id":"\ud800""#), "{line}");
}

#[test]
fn rotation_retains_old_key_and_reads_current_revision_per_request() {
    let (service, dir) = fixture_service();
    write_file(&dir.path().join("r2.key"), &BASE64.encode([42u8; 32]));
    write_file(&dir.path().join("current"), "2\n");
    let response = service.process(&request(
        "wrap",
        &[
            ("dataKeyBase64", jstr(FIXTURE_DATA_KEY)),
            ("context", fixture_context()),
        ],
    ));
    assert!(response.ok(), "{:?}", response.code());
    assert!(
        response
            .text("keyReference")
            .unwrap()
            .starts_with("root-controlled:r2:")
    );
    let old = service.process(&request(
        "unwrap",
        &[
            ("keyReference", jstr(FIXTURE_REFERENCE)),
            ("wrappedKeyBase64", jstr(FIXTURE_WRAPPED)),
            ("context", fixture_context()),
        ],
    ));
    assert_eq!(old.text("dataKeyBase64"), Some(FIXTURE_DATA_KEY));
    // A reference to the new revision round-trips.
    let back = service.process(&request(
        "unwrap",
        &[
            ("keyReference", jstr(response.text("keyReference").unwrap())),
            (
                "wrappedKeyBase64",
                jstr(response.text("wrappedKeyBase64").unwrap()),
            ),
            ("context", fixture_context()),
        ],
    ));
    assert_eq!(back.text("dataKeyBase64"), Some(FIXTURE_DATA_KEY));
}

#[test]
fn tenant_and_authentication_tag_cannot_be_changed() {
    let (service, _dir) = fixture_service();
    let foreign = fixture_context().replace("org-native", "foreign-organisation");
    require_code(
        &service.process(&request(
            "unwrap",
            &[
                ("keyReference", jstr(FIXTURE_REFERENCE)),
                ("wrappedKeyBase64", jstr(FIXTURE_WRAPPED)),
                ("context", foreign),
            ],
        )),
        "KEY_CONTEXT_MISMATCH",
    );
    let mut wrapped = BASE64.decode(FIXTURE_WRAPPED).unwrap();
    wrapped[13] ^= 1;
    require_code(
        &service.process(&request(
            "unwrap",
            &[
                ("keyReference", jstr(FIXTURE_REFERENCE)),
                ("wrappedKeyBase64", jstr(&BASE64.encode(&wrapped))),
                ("context", fixture_context()),
            ],
        )),
        "UNWRAP_FAILED",
    );
    // Absent and null optional properties are different contexts.
    let without_null = fixture_context().replace(r#""policyDecisionId":null,"#, "");
    require_code(
        &service.process(&request(
            "unwrap",
            &[
                ("keyReference", jstr(FIXTURE_REFERENCE)),
                ("wrappedKeyBase64", jstr(FIXTURE_WRAPPED)),
                ("context", without_null),
            ],
        )),
        "KEY_CONTEXT_MISMATCH",
    );
    // Property order of the request does not matter.
    let reordered = r#"{"versionId":"ver-native","documentId":"doc-native","policyDecisionId":null,"actorId":"actor-native","actorType":"system","workspaceId":"workspace-native","organisationId":"org-native","spanId":"span-native","traceId":"trace-native","requestId":"req-native"}"#;
    let response = service.process(&request(
        "unwrap",
        &[
            ("keyReference", jstr(FIXTURE_REFERENCE)),
            ("wrappedKeyBase64", jstr(FIXTURE_WRAPPED)),
            ("context", reordered.to_owned()),
        ],
    ));
    assert_eq!(response.text("dataKeyBase64"), Some(FIXTURE_DATA_KEY));
}

#[test]
fn canonical_base64_and_reference_boundaries() {
    let (service, _dir) = fixture_service();
    let short_key = BASE64.encode([0u8; 31]);
    let unpadded = FIXTURE_DATA_KEY.trim_end_matches('=').to_owned();
    for key in [
        "null".to_owned(),
        "42".to_owned(),
        jstr(""),
        jstr(&format!("{FIXTURE_DATA_KEY}\n")),
        jstr(&unpadded),
        jstr(&short_key),
        jstr(&"A".repeat(132)),
    ] {
        require_code(
            &service.process(&request(
                "wrap",
                &[
                    ("dataKeyBase64", key.clone()),
                    ("context", fixture_context()),
                ],
            )),
            "DATA_KEY_INVALID",
        );
    }
    for reference in [
        "../r1.key".to_owned(),
        "root-controlled:r0:000".to_owned(),
        format!("root-controlled:r01:{}", "0".repeat(64)),
        format!("root-controlled:r1:{}", "A".repeat(64)),
        format!("root-controlled:r1:{}", "0".repeat(63)),
        "x".repeat(129),
    ] {
        require_code(
            &service.process(&request(
                "unwrap",
                &[
                    ("keyReference", jstr(&reference)),
                    ("wrappedKeyBase64", jstr(FIXTURE_WRAPPED)),
                    ("context", fixture_context()),
                ],
            )),
            "KEY_REFERENCE_INVALID",
        );
    }
    require_code(
        &service.process(&request(
            "unwrap",
            &[
                ("keyReference", jstr(FIXTURE_REFERENCE)),
                ("wrappedKeyBase64", jstr(&format!("{FIXTURE_WRAPPED}\n"))),
                ("context", fixture_context()),
            ],
        )),
        "WRAPPED_KEY_INVALID",
    );
    // A revision beyond Number.MAX_SAFE_INTEGER.
    require_code(
        &service.process(&request(
            "unwrap",
            &[
                (
                    "keyReference",
                    jstr(&format!(
                        "root-controlled:r9007199254740992:{}",
                        "0".repeat(64)
                    )),
                ),
                ("wrappedKeyBase64", jstr(FIXTURE_WRAPPED)),
                ("context", fixture_context()),
            ],
        )),
        "KEY_REVISION_INVALID",
    );
    // Not an object context.
    for context in ["[]", "null", "\"x\"", "1"] {
        require_code(
            &service.process(&request(
                "wrap",
                &[
                    ("dataKeyBase64", jstr(FIXTURE_DATA_KEY)),
                    ("context", context.to_owned()),
                ],
            )),
            "KEY_CONTEXT_INVALID",
        );
    }
    require_code(
        &service.process(&request(
            "wrap",
            &[("dataKeyBase64", jstr(FIXTURE_DATA_KEY))],
        )),
        "KEY_CONTEXT_INVALID",
    );
}

#[test]
fn protocol_malformed_size_and_identity_boundaries() {
    let (service, _dir) = fixture_service();
    let oversized = " ".repeat(MAX_REQUEST_BYTES + 1);
    for raw in [
        "",
        "{",
        "[]",
        "null",
        r#"{"version":1,"id":1,"operation":"health"}"#,
        r#"{"version":2,"id":"id","operation":"health"}"#,
        r#"{"version":"1","id":"id","operation":"health"}"#,
        r#"{"id":"id","operation":"health"}"#,
        r#"{"version":1,"operation":"health"}"#,
        r#"{"version":1,"id":"id","operation":"health"} {}"#,
        oversized.as_str(),
    ] {
        require_code(&service.process(raw.as_bytes()), "REQUEST_INVALID");
    }
    require_code(&service.process(&[0xff, b'{', b'}']), "REQUEST_INVALID");
    // 65 astral characters are 130 UTF-16 code units: over the 128 limit.
    let long_id = format!(
        r#"{{"version":1,"id":"{}","operation":"health"}}"#,
        "😃".repeat(65)
    );
    let response = service.process(long_id.as_bytes());
    require_code(&response, "REQUEST_INVALID");
    assert!(
        response.id.is_some(),
        "a string id is echoed even when refused"
    );
    let ok_id = format!(
        r#"{{"version":1,"id":"{}","operation":"health"}}"#,
        "😃".repeat(64)
    );
    assert!(service.process(ok_id.as_bytes()).ok());
    require_code(
        &service.process(&request("unknown", &[])),
        "OPERATION_UNSUPPORTED",
    );
    require_code(
        &service.process(br#"{"version":1,"id":"x","operation":["health"]}"#),
        "OPERATION_UNSUPPORTED",
    );
    for version in ["1.0", "1e0", "10e-1"] {
        let raw = format!(r#"{{"version":{version},"id":"id","operation":"health"}}"#);
        assert!(
            service.process(raw.as_bytes()).ok(),
            "numeric version {version} is JavaScript 1"
        );
    }
    // An invalid request without a string id answers with a null id.
    let line = String::from_utf8(service.process(b"[]").to_json().to_vec()).unwrap();
    assert_eq!(
        line,
        format!(
            r#"{{"version":1,"id":null,"ok":false,"error":{{"code":"REQUEST_INVALID","message":"{FAILURE_MESSAGE}"}}}}"#
        )
    );
}

#[test]
fn request_cannot_override_key_custody_options() {
    let (service, _dir) = fixture_service_with_random(fixed_iv);
    let response = service.process(&request(
        "wrap",
        &[
            ("dataKeyBase64", jstr(FIXTURE_DATA_KEY)),
            ("context", fixture_context()),
            ("keyDirectory", jstr("nonexistent-caller-path")),
            ("unsafeTestMode", "false".to_owned()),
        ],
    ));
    assert_eq!(response.text("keyReference"), Some(FIXTURE_REFERENCE));
}

#[test]
fn root_key_and_revision_failure_is_redacted() {
    let (service, dir) = fixture_service();
    write_file(&dir.path().join("r1.key"), "SECRET-NOT-A-ROOT-KEY");
    let response = service.process(&request(
        "wrap",
        &[
            ("dataKeyBase64", jstr(FIXTURE_DATA_KEY)),
            ("context", fixture_context()),
        ],
    ));
    require_code(&response, "KEY_SERVICE_ERROR");
    let line = String::from_utf8(response.to_json().to_vec()).unwrap();
    let directory = dir.path().to_string_lossy().replace('\\', "\\\\");
    assert!(
        !line.contains(&*directory) && !line.contains("SECRET") && !line.contains(FIXTURE_DATA_KEY)
    );
    for revision in [
        "0",
        "01",
        "-1",
        "9007199254740992",
        "../1",
        "1.0",
        "+1",
        " ",
        "1 1",
    ] {
        write_file(&dir.path().join("current"), revision);
        require_code(
            &service.process(&request("health", &[])),
            "KEY_REVISION_INVALID",
        );
    }
    write_file(&dir.path().join("current"), "3\n");
    require_code(
        &service.process(&request(
            "wrap",
            &[
                ("dataKeyBase64", jstr(FIXTURE_DATA_KEY)),
                ("context", fixture_context()),
            ],
        )),
        "KEY_CUSTODY_INVALID",
    );
    write_file(&dir.path().join("current"), &"1".repeat(2049));
    require_code(
        &service.process(&request("health", &[])),
        "KEY_SERVICE_ERROR",
    );
}

#[test]
fn production_cannot_enable_unsafe_custody() {
    let (_service, dir) = fixture_service();
    for environment in ["", "production", "development"] {
        assert!(
            Service::new(Options {
                key_directory: dir.path().to_path_buf(),
                unsafe_test_mode: true,
                environment: environment.into(),
            })
            .is_err(),
            "unsafe custody accepted in {environment:?}"
        );
    }
    let relative = Service::new(Options {
        key_directory: "relative".into(),
        unsafe_test_mode: false,
        environment: "production".into(),
    });
    assert_eq!(
        relative.err().map(|e| e.code),
        Some("KEY_DIRECTORY_INVALID")
    );
}

#[test]
fn random_source_failure_cannot_publish_wrapped_key() {
    let (service, _dir) = fixture_service_with_random(|_| false);
    let response = service.process(&request(
        "wrap",
        &[
            ("dataKeyBase64", jstr(FIXTURE_DATA_KEY)),
            ("context", fixture_context()),
        ],
    ));
    require_code(&response, "KEY_SERVICE_ERROR");
    assert!(response.result.is_none());
}

#[test]
fn random_wraps_differ_and_round_trip() {
    let (service, _dir) = fixture_service();
    let wrap = || {
        service.process(&request(
            "wrap",
            &[
                ("dataKeyBase64", jstr(FIXTURE_DATA_KEY)),
                ("context", fixture_context()),
            ],
        ))
    };
    let (a, b) = (wrap(), wrap());
    assert_ne!(a.text("wrappedKeyBase64"), b.text("wrappedKeyBase64"));
    assert_eq!(a.text("keyReference"), b.text("keyReference"));
    assert_eq!(
        BASE64
            .decode(a.text("wrappedKeyBase64").unwrap())
            .unwrap()
            .len(),
        60
    );
}

/// Random and mutated frames never panic and always produce a JSON response
/// line the strict parser accepts (a bounded, dependency-free fuzz pass).
#[test]
fn protocol_never_panics() {
    let (service, _dir) = fixture_service();
    let seeds: Vec<Vec<u8>> = [
        r#"{"version":1,"id":"fuzz","operation":"health"}"#,
        r#"{"version":1,"id":"fuzz","operation":"wrap","dataKeyBase64":"bad","context":{"x":"\ud800"}}"#,
        "[]",
        "null",
        r#"{"id":{}}"#,
        r#"{"version":1,"id":"x","operation":[1,2]}"#,
    ]
    .iter()
    .map(|s| s.as_bytes().to_vec())
    .chain([request("unwrap", &[
        ("keyReference", jstr(FIXTURE_REFERENCE)),
        ("wrappedKeyBase64", jstr(FIXTURE_WRAPPED)),
        ("context", fixture_context()),
    ])])
    .collect();
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for round in 0..20_000 {
        let mut frame = if round % 4 == 0 {
            (0..next() % 96).map(|_| next() as u8).collect::<Vec<u8>>()
        } else {
            seeds[(next() % seeds.len() as u64) as usize].clone()
        };
        for _ in 0..(next() % 6) {
            if frame.is_empty() {
                break;
            }
            let position = (next() % frame.len() as u64) as usize;
            match next() % 3 {
                0 => frame[position] = next() as u8,
                1 => {
                    frame.remove(position);
                }
                _ => frame.insert(position, b"{}[]\":,\\u0d8e1- "[(next() % 16) as usize]),
            }
        }
        let response = service.process(&frame);
        let line = response.to_json();
        let text = std::str::from_utf8(&line).expect("response is UTF-8");
        assert!(
            json::parse(text).is_ok(),
            "invalid response JSON for {frame:?}: {text}"
        );
        assert!(!line.contains(&b'\n'));
    }
}
