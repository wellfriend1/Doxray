//! The real Unix-socket server and the binary (Linux/Unix only).
#![cfg(unix)]

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use wf_envelope_key_service::server::{self, StopHandle};
use wf_envelope_key_service::{MAX_REQUEST_BYTES, Options, Service, json};

struct Running {
    stop: StopHandle,
    thread: Option<std::thread::JoinHandle<Result<(), wf_envelope_key_service::ServiceError>>>,
    socket: PathBuf,
    service: Arc<Service>,
    _dir: TempDir,
}

impl Running {
    fn shutdown(&mut self) -> Result<(), wf_envelope_key_service::ServiceError> {
        self.stop.stop();
        self.thread
            .take()
            .map(|t| t.join().unwrap())
            .unwrap_or(Ok(()))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn start(name: &str) -> Running {
    let (service, dir) = fixture_service();
    let socket = dir.path().join(name);
    let listener = server::listen(&socket, true).expect("listen");
    assert_eq!(
        std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o660
    );
    let service = Arc::new(service);
    let stop = StopHandle::new();
    let thread = {
        let (service, socket, stop) = (service.clone(), socket.clone(), stop.clone());
        std::thread::spawn(move || server::serve(service, listener, &socket, &stop))
    };
    Running {
        stop,
        thread: Some(thread),
        socket,
        service,
        _dir: dir,
    }
}

fn exchange(socket: &Path, frame: &[u8]) -> Vec<u8> {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(frame).unwrap();
    let mut body = Vec::new();
    stream.read_to_end(&mut body).unwrap();
    body
}

fn text_field(line: &str, field: &str) -> Option<String> {
    let value = json::parse(line.trim_end()).unwrap();
    value.get("result")?.get(field)?.as_text()
}

#[test]
fn concurrent_round_trips_and_cancellation() {
    let mut running = start("s.sock");
    let workers: Vec<_> = (0..24)
        .map(|_| {
            let socket = running.socket.clone();
            let service = running.service.clone();
            std::thread::spawn(move || {
                let mut frame = request(
                    "wrap",
                    &[
                        ("dataKeyBase64", jstr(FIXTURE_DATA_KEY)),
                        ("context", fixture_context()),
                    ],
                );
                frame.push(b'\n');
                let body = String::from_utf8(exchange(&socket, &frame)).unwrap();
                assert!(
                    body.ends_with('\n') && body.matches('\n').count() == 1,
                    "{body}"
                );
                let reference = text_field(&body, "keyReference").expect("wrap succeeded");
                let wrapped = text_field(&body, "wrappedKeyBase64").unwrap();
                let back = service.process(&request(
                    "unwrap",
                    &[
                        ("keyReference", jstr(&reference)),
                        ("wrappedKeyBase64", jstr(&wrapped)),
                        ("context", fixture_context()),
                    ],
                ));
                assert_eq!(back.text("dataKeyBase64"), Some(FIXTURE_DATA_KEY));
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
    // An active custody socket is never replaced.
    assert_eq!(
        server::listen(&running.socket, true).err().map(|e| e.code),
        Some("SOCKET_ALREADY_ACTIVE")
    );
    // Cancellation closes an idle connection without answering it.
    let mut idle = UnixStream::connect(&running.socket).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    running.shutdown().unwrap();
    idle.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut byte = [0u8; 1];
    assert!(
        !matches!(idle.read(&mut byte), Ok(1)),
        "cancelled server left the idle connection live"
    );
    assert!(
        !running.socket.exists(),
        "the socket file is removed on shutdown"
    );
}

#[test]
fn complete_responses() {
    let running = start("complete.sock");
    let workers: Vec<_> = (0..24)
        .map(|_| {
            let socket = running.socket.clone();
            std::thread::spawn(move || {
                for _ in 0..4 {
                    let mut frame = request("health", &[]);
                    frame.push(b'\n');
                    let body = exchange(&socket, &frame);
                    assert!(!body.is_empty() && body.len() <= MAX_REQUEST_BYTES);
                    assert_eq!(body.last(), Some(&b'\n'));
                    let line = String::from_utf8(body).unwrap();
                    assert!(line.contains(r#""ok":true"#), "{line}");
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
}

#[test]
fn frame_limits_and_incomplete_frames() {
    let running = start("limits.sock");
    // Exactly one frame is read; data after the newline is ignored.
    let mut frame = request("health", &[]);
    frame.extend_from_slice(b"\n{\"ignored\":true}\n");
    let body = String::from_utf8(exchange(&running.socket, &frame)).unwrap();
    assert!(body.contains(r#""ok":true"#), "{body}");
    // A frame of MAX_REQUEST_BYTES bytes, newline included, is accepted.
    let mut padded = request("health", &[]);
    padded.resize(MAX_REQUEST_BYTES - 1, b' ');
    padded.push(b'\n');
    let body = String::from_utf8(exchange(&running.socket, &padded)).unwrap();
    assert!(body.contains(r#""ok":true"#), "{body}");
    // One byte more is refused.
    let mut oversized = request("health", &[]);
    oversized.resize(MAX_REQUEST_BYTES, b' ');
    oversized.push(b'\n');
    let mut stream = UnixStream::connect(&running.socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let _ = stream.write_all(&oversized);
    let mut body = Vec::new();
    let _ = stream.read_to_end(&mut body);
    let body = String::from_utf8(body).unwrap();
    assert!(
        body.contains(r#""code":"REQUEST_INVALID""#) && body.contains(r#""id":null"#),
        "{body}"
    );
    // A connection closed before the newline is closed without an answer,
    // as the Node service did (tests/node_interop.rs compares both).
    let mut stream = UnixStream::connect(&running.socket).unwrap();
    stream.write_all(&request("health", &[])).unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut body = String::new();
    stream.read_to_string(&mut body).unwrap();
    assert_eq!(body, "", "truncated input must not be answered");
}

#[test]
fn listener_does_not_overwrite_regular_files_or_follow_relative_paths() {
    let dir = TempDir::new("listen");
    let target = dir.path().join("not-a-socket");
    write_file(&target, "preserve");
    assert_eq!(
        server::listen(&target, true).err().map(|e| e.code),
        Some("SOCKET_PATH_OCCUPIED")
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "preserve");
    assert_eq!(
        server::listen(Path::new("relative.sock"), true)
            .err()
            .map(|e| e.code),
        Some("SOCKET_PATH_INVALID")
    );
    assert_eq!(
        server::listen(&dir.path().join("missing/s.sock"), true)
            .err()
            .map(|e| e.code),
        Some("SOCKET_PATH_INVALID")
    );
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(dir.path(), &link).unwrap();
    assert_eq!(
        server::listen(&link.join("s.sock"), true)
            .err()
            .map(|e| e.code),
        Some("SOCKET_PATH_INVALID")
    );
}

#[test]
fn stale_sockets_are_replaced_only_when_private() {
    let dir = TempDir::new("stale");
    let socket = dir.path().join("stale.sock");
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert_eq!(
        server::listen(&socket, false).err().map(|e| e.code),
        Some("SOCKET_CUSTODY_INVALID")
    );
    assert!(
        std::fs::symlink_metadata(&socket)
            .unwrap()
            .file_type()
            .is_socket()
    );
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o660)).unwrap();
    let listener = server::listen(&socket, false).expect("a private stale socket is replaced");
    drop(listener);
}

#[test]
fn production_root_ownership_and_mode() {
    let dir = fixture_directory();
    let options = || Options {
        key_directory: dir.path().to_path_buf(),
        unsafe_test_mode: false,
        environment: "production".into(),
    };
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        assert_eq!(
            Service::new(options()).err().map(|e| e.code),
            Some("KEY_CUSTODY_INVALID"),
            "non-root production custody accepted"
        );
        return;
    }
    Service::new(options()).expect("root-only custody accepted");
    let current = dir.path().join("current");
    std::fs::set_permissions(&current, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert!(
        Service::new(options()).is_err(),
        "group-readable root custody accepted"
    );
    std::fs::set_permissions(&current, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o750)).unwrap();
    assert!(
        Service::new(options()).is_err(),
        "group-accessible key directory accepted"
    );
}

#[test]
fn symlink_cannot_change_key_custody() {
    let (service, dir) = fixture_service();
    let key = dir.path().join("r1.key");
    std::fs::rename(&key, dir.path().join("saved.key")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("saved.key"), &key).unwrap();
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
    let current = dir.path().join("current");
    std::fs::rename(&current, dir.path().join("saved-current")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("saved-current"), &current).unwrap();
    require_code(
        &service.process(&request("health", &[])),
        "KEY_CUSTODY_INVALID",
    );
}

const BINARY: &str = env!("CARGO_BIN_EXE_wellfriend-envelope-key-service");

#[test]
fn binary_identity_ready_line_and_signal_shutdown() {
    let version = Command::new(BINARY).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout).unwrap(),
        "wellfriend-envelope-key-service/rust-v1\n"
    );

    let keys = fixture_directory();
    let run = TempDir::new("run");
    let socket = run.path().join("service.sock");
    let mut child = Command::new(BINARY)
        .env("WF_KEY_SERVICE_ENV", "test")
        .env("WF_KEY_SERVICE_UNSAFE_TEST_MODE", "true")
        .env("WF_KEY_DIRECTORY", keys.path())
        .env("WF_KEY_SERVICE_SOCKET", &socket)
        .env_remove("NODE_ENV")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready, "wellfriend-envelope-key-service ready\n");
    assert_eq!(
        std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o660
    );
    let mut frame = request("health", &[]);
    frame.push(b'\n');
    let body = String::from_utf8(exchange(&socket, &frame)).unwrap();
    assert_eq!(
        body,
        "{\"version\":1,\"id\":\"test-request\",\"ok\":true,\"result\":{\"provider\":\"root-controlled-unix-v1\",\"activeRevision\":1}}\n"
    );
    let probe = Command::new(BINARY)
        .arg("--health-check")
        .env("WF_KEY_SERVICE_SOCKET", &socket)
        .output()
        .unwrap();
    assert!(probe.status.success());
    assert_eq!(
        String::from_utf8(probe.stdout).unwrap(),
        "ENVELOPE_KEY_SERVICE_HEALTHY activeRevision=1\n"
    );
    // SAFETY: signalling our own child process.
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    let status = child.wait().unwrap();
    assert!(status.success(), "{status:?}");
    assert!(!socket.exists(), "socket removed on SIGTERM");
    let probe = Command::new(BINARY)
        .arg("--health-check")
        .env("WF_KEY_SERVICE_SOCKET", &socket)
        .output()
        .unwrap();
    assert!(!probe.status.success());
    assert_eq!(
        String::from_utf8(probe.stdout).unwrap(),
        "ENVELOPE_KEY_SERVICE_UNHEALTHY\n"
    );
    // Unknown arguments are refused.
    let unknown = Command::new(BINARY)
        .arg("--serve-anything")
        .output()
        .unwrap();
    assert!(!unknown.status.success());

    // Unsafe custody is refused outside the test environment and with
    // NODE_ENV=production; failures print no path.
    for (environment, node_env) in [("production", "test"), ("test", "production"), ("", "")] {
        let output = Command::new(BINARY)
            .env("WF_KEY_SERVICE_ENV", environment)
            .env("NODE_ENV", node_env)
            .env("WF_KEY_SERVICE_UNSAFE_TEST_MODE", "true")
            .env("WF_KEY_DIRECTORY", keys.path())
            .env("WF_KEY_SERVICE_SOCKET", &socket)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            "ENVELOPE_KEY_SERVICE_FAILED\n"
        );
        assert!(output.stdout.is_empty());
    }
}
