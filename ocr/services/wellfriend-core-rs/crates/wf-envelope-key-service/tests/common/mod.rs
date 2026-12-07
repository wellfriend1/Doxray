//! Shared fixtures: the Node known-answer vector and a private key directory.
#![allow(dead_code)]

use std::path::Path;

use wf_envelope_key_service::{Options, Random, Response, Service};

pub const FIXTURE_ROOT_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
pub const FIXTURE_DATA_KEY: &str = "//79/Pv6+fj39vX08/Lx8O/u7ezr6uno5+bl5OPi4eA=";
pub const FIXTURE_WRAPPED: &str =
    "AQIDBAUGBwgJCgsMTAunNLphVI2zY1nruq9DjfoUpykXbgl+u1SWs+PhG9itrQwSfIe5LUa5HMB9VJcl";
pub const FIXTURE_REFERENCE: &str =
    "root-controlled:r1:67c64314a4ed96b420c6fc73f51cfd522fd093a7a3397ca4df5269a949d41da2";
/// The IV of the known-answer vector (bytes 1..=12).
pub const FIXTURE_IV: [u8; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];

pub fn fixed_iv(buffer: &mut [u8]) -> bool {
    buffer.copy_from_slice(&FIXTURE_IV);
    true
}

/// The context of the known-answer vector, as JSON.
pub fn fixture_context() -> String {
    r#"{"requestId":"req-native","traceId":"trace-native","spanId":"span-native","organisationId":"org-native","workspaceId":"workspace-native","actorType":"system","actorId":"actor-native","policyDecisionId":null,"documentId":"doc-native","versionId":"ver-native"}"#.to_owned()
}

/// A JSON string literal.
pub fn jstr(value: &str) -> String {
    let mut out = String::from("\"");
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A request frame with the given raw JSON fields.
pub fn request(operation: &str, fields: &[(&str, String)]) -> Vec<u8> {
    let mut out = format!(
        r#"{{"version":1,"id":"test-request","operation":{}"#,
        jstr(operation)
    );
    for (name, value) in fields {
        out.push_str(&format!(",{}:{value}", jstr(name)));
    }
    out.push('}');
    out.into_bytes()
}

pub fn require_code(response: &Response, code: &str) {
    assert!(!response.ok(), "wanted {code}, got success");
    assert_eq!(response.code(), Some(code), "wanted {code}");
}

pub fn write_file(path: &Path, content: &str) {
    std::fs::write(path, content).unwrap();
}

pub struct TempDir(std::path::PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "wf-key-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A key directory with revision 1 = the fixture root key.
pub fn fixture_directory() -> TempDir {
    let dir = TempDir::new("keys");
    write_file(&dir.path().join("r1.key"), &format!("{FIXTURE_ROOT_KEY}\n"));
    write_file(&dir.path().join("current"), "1\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["r1.key", "current"] {
            std::fs::set_permissions(
                dir.path().join(name),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
    }
    dir
}

pub fn fixture_service_with_random(random: Random) -> (Service, TempDir) {
    let dir = fixture_directory();
    let service = Service::with_random(
        Options {
            key_directory: dir.path().to_path_buf(),
            unsafe_test_mode: true,
            environment: "test".into(),
        },
        random,
    )
    .unwrap();
    (service, dir)
}

pub fn fixture_service() -> (Service, TempDir) {
    let dir = fixture_directory();
    let service = Service::new(Options {
        key_directory: dir.path().to_path_buf(),
        unsafe_test_mode: true,
        environment: "test".into(),
    })
    .unwrap();
    (service, dir)
}
