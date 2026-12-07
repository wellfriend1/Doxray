//! Cross-runtime proof against the production Node service.
//!
//! `scripts/fixtures/legacy-envelope-key-service.mjs` is the production
//! `/usr/local/lib/wellfriend-envelope-key-service/server.mjs` (byte-identical
//! apart from its first line). Both services run on the same key directory
//! (two revisions) and must agree:
//!
//! - envelopes wrapped by Node unwrap under Rust and the reverse;
//! - key references (the context digests) are identical for the same
//!   context, including lone surrogates, integer-like keys and numbers;
//! - health and every refused request class answer with the same `ok`, `id`
//!   and error `code`.
//!
//! Documented differences (QF-2120), asserted below:
//! 1. Error `message` text: Node names the failure ("Key context does not
//!    match."); Rust, like the reviewed Go service, always says
//!    "Envelope key-service operation could not be completed." Clients key on
//!    `code`; the message only reaches logs.
//! 2. A reference to a revision whose key file is missing: Node leaks the
//!    file-system error code `ENOENT`; Rust answers `KEY_CUSTODY_INVALID`.
//! 3. An invalid active-revision file: Node answers `KEY_SERVICE_ERROR`; Rust
//!    answers `KEY_REVISION_INVALID`.
//! 4. Custody failures in production mode (wrong owner, mode or a symlink):
//!    Node answers `KEY_SERVICE_ERROR` (and follows symlinks); Rust answers
//!    `KEY_CUSTODY_INVALID` and refuses symlinks.
#![cfg(unix)]

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use common::*;
use wf_envelope_key_service::json::{self, Value};

const BINARY: &str = env!("CARGO_BIN_EXE_wellfriend-envelope-key-service");

struct Server {
    child: Child,
    socket: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: signalling our own child process.
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        let _ = self.child.wait();
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..")
}

fn spawn(mut command: Command, keys: &Path, socket: &Path) -> Server {
    command
        .env("WF_KEY_SERVICE_ENV", "test")
        .env("NODE_ENV", "test")
        .env("WF_KEY_SERVICE_UNSAFE_TEST_MODE", "true");
    start(command, keys, socket)
}

/// Production custody: no unsafe test mode, `NODE_ENV=production`.
fn spawn_production(mut command: Command, keys: &Path, socket: &Path) -> Server {
    command
        .env("WF_KEY_SERVICE_ENV", "production")
        .env("NODE_ENV", "production")
        .env_remove("WF_KEY_SERVICE_UNSAFE_TEST_MODE");
    start(command, keys, socket)
}

fn start(mut command: Command, keys: &Path, socket: &Path) -> Server {
    let mut child = command
        .env("WF_KEY_DIRECTORY", keys)
        .env("WF_KEY_SERVICE_SOCKET", socket)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start key service");
    let mut ready = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready.trim(), "wellfriend-envelope-key-service ready");
    Server {
        child,
        socket: socket.to_path_buf(),
    }
}

fn call(server: &Server, frame: &[u8]) -> String {
    let mut stream = UnixStream::connect(&server.socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let _ = stream.write_all(frame);
    let mut body = String::new();
    let _ = stream.read_to_string(&mut body);
    assert!(body.ends_with('\n'), "incomplete response {body:?}");
    body
}

fn parsed(line: &str) -> Value {
    json::parse(line.trim_end()).unwrap()
}

fn field(line: &str, name: &str) -> String {
    parsed(line)
        .get("result")
        .and_then(|result| result.get(name))
        .and_then(Value::as_text)
        .unwrap_or_else(|| panic!("no result.{name} in {line}"))
}

/// `(ok, id, code)` of a response line.
fn outcome(line: &str) -> (bool, Option<Value>, Option<String>) {
    let value = parsed(line);
    let ok = value.get("ok") == Some(&Value::Bool(true));
    let id = value.get("id").cloned();
    let code = value
        .get("error")
        .and_then(|e| e.get("code"))
        .and_then(Value::as_text);
    (ok, id, code)
}

fn framed(mut frame: Vec<u8>) -> Vec<u8> {
    frame.push(b'\n');
    frame
}

#[test]
fn rust_and_node_services_interoperate() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("skipping the Node interop proof: node is not installed");
        return;
    }
    let keys = fixture_directory();
    let second_root = BASE64.encode([0x5au8; 32]);
    write_file(&keys.path().join("r2.key"), &format!("{second_root}\n"));
    write_file(&keys.path().join("r3.key"), "not-a-root-key\n");
    write_file(&keys.path().join("current"), "2\n");
    let run = TempDir::new("interop");
    let mut node_command = Command::new("node");
    node_command.arg(repo_root().join("scripts/fixtures/legacy-envelope-key-service.mjs"));
    let node = spawn(node_command, keys.path(), &run.path().join("node.sock"));
    let rust = spawn(
        Command::new(BINARY),
        keys.path(),
        &run.path().join("rust.sock"),
    );

    // Health: identical bytes.
    let health = framed(request("health", &[]));
    assert_eq!(call(&node, &health), call(&rust, &health));
    assert!(call(&rust, &health).contains(r#""activeRevision":2"#));
    // The cutover probe (`--health-check`) reads both services.
    for server in [&node, &rust] {
        let probe = Command::new(BINARY)
            .arg("--health-check")
            .env("WF_KEY_SERVICE_SOCKET", &server.socket)
            .output()
            .unwrap();
        assert!(probe.status.success());
        assert_eq!(
            String::from_utf8(probe.stdout).unwrap(),
            "ENVELOPE_KEY_SERVICE_HEALTHY activeRevision=2\n"
        );
    }

    // The persisted r1 envelope unwraps under both.
    let legacy = framed(request(
        "unwrap",
        &[
            ("keyReference", jstr(FIXTURE_REFERENCE)),
            ("wrappedKeyBase64", jstr(FIXTURE_WRAPPED)),
            ("context", fixture_context()),
        ],
    ));
    assert_eq!(call(&node, &legacy), call(&rust, &legacy));
    assert_eq!(
        field(&call(&rust, &legacy), "dataKeyBase64"),
        FIXTURE_DATA_KEY
    );

    // Wrap on one side, unwrap on the other, for contexts that exercise the
    // canonical serialisation.
    let contexts = [
        fixture_context(),
        r#"{"2":"two","10":"ten","01":"one","z":[1e-7,1e-6,1e20,1e21,-0,0.1,123.456e5],"unicode":"<>&  😃","nested":{"𐀀":1,"":2}}"#.to_owned(),
        r#"{"\ud800":1,"\udfff":"\ud800","pair":"𐀀","overflow":1e400,"control":"\b\f\n\r\t\u0001\u001f","slash":"\/"}"#.to_owned(),
        r#"{"a":1,"b":2,"a":3,"deep":[[[{"k":[true,false,null]}]]],"empty":{},"list":[]}"#.to_owned(),
        r#"{"organisationId":"org_1","legacyMarker":3,"actorType":"user","toolJobId":null,"versionId":null}"#.to_owned(),
    ];
    for (index, context) in contexts.iter().enumerate() {
        let data_key = BASE64.encode([index as u8 + 1; 32]);
        let wrap = framed(request(
            "wrap",
            &[
                ("dataKeyBase64", jstr(&data_key)),
                ("context", context.clone()),
            ],
        ));
        let by_node = call(&node, &wrap);
        let by_rust = call(&rust, &wrap);
        let reference = field(&by_node, "keyReference");
        assert!(reference.starts_with("root-controlled:r2:"), "{reference}");
        assert_eq!(
            reference,
            field(&by_rust, "keyReference"),
            "context digest differs for {context}"
        );
        for (wrapped_by, unwrapper) in [(&by_node, &rust), (&by_rust, &node)] {
            let unwrap = framed(request(
                "unwrap",
                &[
                    ("keyReference", jstr(&reference)),
                    (
                        "wrappedKeyBase64",
                        jstr(&field(wrapped_by, "wrappedKeyBase64")),
                    ),
                    ("context", context.clone()),
                ],
            ));
            assert_eq!(
                field(&call(unwrapper, &unwrap), "dataKeyBase64"),
                data_key,
                "{context}"
            );
        }
    }

    // Refused requests: same ok / id / code.
    let mut tampered = BASE64.decode(FIXTURE_WRAPPED).unwrap();
    tampered[13] ^= 1;
    let foreign = fixture_context().replace("org-native", "foreign-organisation");
    let mut oversized = request("health", &[]);
    oversized.resize(32 * 1024 + 1, b' ');
    let unwrap_with = |reference: &str, wrapped: &str, context: &str| {
        framed(request(
            "unwrap",
            &[
                ("keyReference", jstr(reference)),
                ("wrappedKeyBase64", jstr(wrapped)),
                ("context", context.to_owned()),
            ],
        ))
    };
    let r3_reference = {
        let wrap = framed(request(
            "wrap",
            &[
                ("dataKeyBase64", jstr(FIXTURE_DATA_KEY)),
                ("context", fixture_context()),
            ],
        ));
        field(&call(&rust, &wrap), "keyReference").replace(":r2:", ":r3:")
    };
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("bad JSON", b"{\n".to_vec(), "REQUEST_INVALID"),
        ("not an object", b"[]\n".to_vec(), "REQUEST_INVALID"),
        (
            "wrong version",
            br#"{"version":2,"id":"v","operation":"health"}"#.to_vec(),
            "REQUEST_INVALID",
        ),
        (
            "string version",
            br#"{"version":"1","id":"v","operation":"health"}"#.to_vec(),
            "REQUEST_INVALID",
        ),
        (
            "missing id",
            br#"{"version":1,"operation":"health"}"#.to_vec(),
            "REQUEST_INVALID",
        ),
        (
            "numeric id",
            br#"{"version":1,"id":7,"operation":"health"}"#.to_vec(),
            "REQUEST_INVALID",
        ),
        (
            "id over 128 code units",
            format!(
                r#"{{"version":1,"id":"{}","operation":"health"}}"#,
                "😃".repeat(65)
            )
            .into_bytes(),
            "REQUEST_INVALID",
        ),
        ("oversized frame", oversized, "REQUEST_INVALID"),
        (
            "unknown operation",
            request("rotate", &[]),
            "OPERATION_UNSUPPORTED",
        ),
        (
            "missing operation",
            br#"{"version":1,"id":"o"}"#.to_vec(),
            "OPERATION_UNSUPPORTED",
        ),
        (
            "bad data key",
            request(
                "wrap",
                &[
                    ("dataKeyBase64", jstr("AAAA")),
                    ("context", fixture_context()),
                ],
            ),
            "DATA_KEY_INVALID",
        ),
        (
            "non-canonical data key",
            request(
                "wrap",
                &[
                    (
                        "dataKeyBase64",
                        jstr(FIXTURE_DATA_KEY.trim_end_matches('=')),
                    ),
                    ("context", fixture_context()),
                ],
            ),
            "DATA_KEY_INVALID",
        ),
        (
            "array context",
            request(
                "wrap",
                &[
                    ("dataKeyBase64", jstr(FIXTURE_DATA_KEY)),
                    ("context", "[]".into()),
                ],
            ),
            "KEY_CONTEXT_INVALID",
        ),
        (
            "bad reference",
            unwrap_with("../r1.key", FIXTURE_WRAPPED, &fixture_context()),
            "KEY_REFERENCE_INVALID",
        ),
        (
            "zero revision",
            unwrap_with(
                &format!("root-controlled:r0:{}", "0".repeat(64)),
                FIXTURE_WRAPPED,
                &fixture_context(),
            ),
            "KEY_REFERENCE_INVALID",
        ),
        (
            "context mismatch",
            unwrap_with(FIXTURE_REFERENCE, FIXTURE_WRAPPED, &foreign),
            "KEY_CONTEXT_MISMATCH",
        ),
        (
            "tampered tag",
            unwrap_with(
                FIXTURE_REFERENCE,
                &BASE64.encode(&tampered),
                &fixture_context(),
            ),
            "UNWRAP_FAILED",
        ),
        (
            "wrong revision key",
            unwrap_with(
                &FIXTURE_REFERENCE.replace(":r1:", ":r2:"),
                FIXTURE_WRAPPED,
                &fixture_context(),
            ),
            "UNWRAP_FAILED",
        ),
        (
            "short wrapped key",
            unwrap_with(
                FIXTURE_REFERENCE,
                &BASE64.encode([0u8; 59]),
                &fixture_context(),
            ),
            "WRAPPED_KEY_INVALID",
        ),
        (
            "malformed root key",
            unwrap_with(&r3_reference, FIXTURE_WRAPPED, &fixture_context()),
            "KEY_SERVICE_ERROR",
        ),
    ];
    for (name, frame, code) in cases {
        let frame = if frame.ends_with(b"\n") {
            frame
        } else {
            framed(frame)
        };
        let (node_line, rust_line) = (call(&node, &frame), call(&rust, &frame));
        let (node_outcome, rust_outcome) = (outcome(&node_line), outcome(&rust_line));
        assert_eq!(
            node_outcome, rust_outcome,
            "{name}: node {node_line} rust {rust_line}"
        );
        assert!(!rust_outcome.0, "{name}");
        assert_eq!(rust_outcome.2.as_deref(), Some(code), "{name}: {rust_line}");
        // Difference 1: the message text.
        assert!(rust_line.contains("Envelope key-service operation could not be completed."));
    }

    // A lone-surrogate id is echoed identically.
    let lone = br#"{"version":1,"id":"\ud800","operation":"health"}"#.to_vec();
    let lone = framed(lone);
    assert_eq!(call(&node, &lone), call(&rust, &lone));

    // Difference 2: a missing revision key file.
    let missing = unwrap_with(
        &r3_reference.replace(":r3:", ":r9:"),
        FIXTURE_WRAPPED,
        &fixture_context(),
    );
    assert_eq!(outcome(&call(&node, &missing)).2.as_deref(), Some("ENOENT"));
    assert_eq!(
        outcome(&call(&rust, &missing)).2.as_deref(),
        Some("KEY_CUSTODY_INVALID")
    );

    // Difference 3: an invalid active revision, read per request by both.
    write_file(&keys.path().join("current"), "0\n");
    assert_eq!(
        outcome(&call(&node, &health)).2.as_deref(),
        Some("KEY_SERVICE_ERROR")
    );
    assert_eq!(
        outcome(&call(&rust, &health)).2.as_deref(),
        Some("KEY_REVISION_INVALID")
    );
}

/// Raw exchange: writes `bytes`, optionally half-closes, returns whatever the
/// server sends before closing (possibly nothing).
fn exchange(server: &Server, bytes: &[u8], half_close: bool) -> String {
    let mut stream = UnixStream::connect(&server.socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let _ = stream.write_all(bytes);
    if half_close {
        stream.shutdown(std::net::Shutdown::Write).unwrap();
    }
    let mut body = String::new();
    let _ = stream.read_to_string(&mut body);
    body
}

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

/// Production mode on both runtimes: truncated input, socket access (the
/// service's only authentication is the socket's 0660 root:root mode), and
/// custody refusals (difference 4).
#[test]
fn production_custody_truncation_and_socket_access_match_node() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("skipping the Node production proof: node is not installed");
        return;
    }
    if !is_root() {
        eprintln!("skipping the Node production proof: production custody needs root");
        return;
    }
    let keys = fixture_directory();
    let run = TempDir::new("production");
    // Traversable by an unprivileged client, so only the socket mode decides.
    std::fs::set_permissions(run.path(), std::fs::Permissions::from_mode(0o711)).unwrap();
    let mut node_command = Command::new("node");
    node_command.arg(repo_root().join("scripts/fixtures/legacy-envelope-key-service.mjs"));
    let node = spawn_production(node_command, keys.path(), &run.path().join("node.sock"));
    let rust = spawn_production(
        Command::new(BINARY),
        keys.path(),
        &run.path().join("rust.sock"),
    );
    let health = framed(request("health", &[]));
    assert_eq!(call(&node, &health), call(&rust, &health));

    // Socket mode: 0660 on both.
    for server in [&node, &rust] {
        let metadata = std::fs::metadata(&server.socket).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o660);
    }

    // Truncated input: a frame without its newline, then end of stream, is
    // closed without an answer by both. Empty input likewise.
    for partial in [
        request("health", &[]),
        b"{\"version\":1,\"id\":\"t\",\"oper".to_vec(),
        Vec::new(),
    ] {
        assert_eq!(exchange(&node, &partial, true), "");
        assert_eq!(exchange(&rust, &partial, true), "");
    }
    // Bytes after the first newline are ignored by both.
    let mut two = framed(request("health", &[]));
    two.extend_from_slice(b"{\"version\":1,\"id\":\"second\",\"operation\":\"health\"}\n");
    assert_eq!(exchange(&node, &two, true), exchange(&rust, &two, true));

    // Socket access: a client outside the socket's group is refused by the
    // kernel on both; the same uid inside group 0 is served by both.
    let probe_binary = run.path().join("probe");
    std::fs::copy(BINARY, &probe_binary).unwrap();
    std::fs::set_permissions(&probe_binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    for server in [&node, &rust] {
        let outsider = Command::new(&probe_binary)
            .arg("--health-check")
            .env("WF_KEY_SERVICE_SOCKET", &server.socket)
            .uid(65534)
            .gid(65534)
            .output()
            .unwrap();
        assert!(!outsider.status.success(), "an outsider reached the socket");
        assert_eq!(
            String::from_utf8(outsider.stdout).unwrap(),
            "ENVELOPE_KEY_SERVICE_UNHEALTHY\n"
        );
        let member = Command::new(&probe_binary)
            .arg("--health-check")
            .env("WF_KEY_SERVICE_SOCKET", &server.socket)
            .uid(65534)
            .gid(0)
            .output()
            .unwrap();
        assert!(member.status.success(), "a socket-group client was refused");
    }

    // A wrong root key for a valid reference: UNWRAP_FAILED on both.
    let wrong_root = BASE64.encode([0x33u8; 32]);
    write_file(&keys.path().join("r2.key"), &format!("{wrong_root}\n"));
    std::fs::set_permissions(
        keys.path().join("r2.key"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let wrong_key = framed(request(
        "unwrap",
        &[
            (
                "keyReference",
                jstr(&FIXTURE_REFERENCE.replace(":r1:", ":r2:")),
            ),
            ("wrappedKeyBase64", jstr(FIXTURE_WRAPPED)),
            ("context", fixture_context()),
        ],
    ));
    assert_eq!(
        outcome(&call(&node, &wrong_key)),
        outcome(&call(&rust, &wrong_key))
    );
    assert_eq!(
        outcome(&call(&rust, &wrong_key)).2.as_deref(),
        Some("UNWRAP_FAILED")
    );

    // Difference 4: custody refusals. Node: KEY_SERVICE_ERROR; Rust:
    // KEY_CUSTODY_INVALID. Both refuse; neither answers with key material.
    let wrap = framed(request(
        "wrap",
        &[
            ("dataKeyBase64", jstr(FIXTURE_DATA_KEY)),
            ("context", fixture_context()),
        ],
    ));
    let key = keys.path().join("r1.key");
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert_eq!(
        outcome(&call(&node, &wrap)).2.as_deref(),
        Some("KEY_SERVICE_ERROR")
    );
    assert_eq!(
        outcome(&call(&rust, &wrap)).2.as_deref(),
        Some("KEY_CUSTODY_INVALID")
    );
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(outcome(&call(&node, &wrap)).0);
    assert!(outcome(&call(&rust, &wrap)).0);
    let current = keys.path().join("current");
    std::fs::set_permissions(&current, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        outcome(&call(&node, &health)).2.as_deref(),
        Some("KEY_SERVICE_ERROR")
    );
    assert_eq!(
        outcome(&call(&rust, &health)).2.as_deref(),
        Some("KEY_CUSTODY_INVALID")
    );
    std::fs::set_permissions(&current, std::fs::Permissions::from_mode(0o600)).unwrap();
    // A symlinked root key: Node follows it, Rust refuses.
    std::fs::rename(&key, keys.path().join("saved.key")).unwrap();
    std::os::unix::fs::symlink(keys.path().join("saved.key"), &key).unwrap();
    assert!(outcome(&call(&node, &wrap)).0);
    assert_eq!(
        outcome(&call(&rust, &wrap)).2.as_deref(),
        Some("KEY_CUSTODY_INVALID")
    );
    for line in [call(&node, &wrap), call(&rust, &health)] {
        assert!(!line.contains(FIXTURE_ROOT_KEY));
    }
}
