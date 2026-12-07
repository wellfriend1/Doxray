//! Shared helpers for the storage and envelope integration tests.

#![allow(dead_code)]

use std::path::PathBuf;

use serde_json::Value;

#[path = "../../../../test-support/recorded_oracle.rs"]
mod recorded_oracle;

/// The repository root (`services/wellfriend-core-rs/crates/wf-foundation`
/// is four levels below it).
pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../..")
        .canonicalize()
        .expect("repository root")
}

/// QF-5222: `tests/fixtures/ts-oracle.mjs <mode>` loaded TypeScript storage
/// modules that were deleted with the TypeScript backend; its answers to
/// `input` are replayed from `test-fixtures/retired-ts-oracles`.
pub fn ts_oracle(mode: &str, input: &Value) -> Option<Value> {
    ts_fixture("ts-oracle.mjs", mode, input)
}

/// The recorded answer of `tests/fixtures/<fixture> <mode>` to `input`.
pub fn ts_fixture(fixture: &str, mode: &str, input: &Value) -> Option<Value> {
    let script =
        format!("services/wellfriend-core-rs/crates/wf-foundation/tests/fixtures/{fixture}");
    Some(recorded_oracle::answer_with_args(
        "wf-foundation-ts-oracle",
        &script,
        &[mode],
        &[("NODE_ENV", "test".to_owned())],
        input,
    ))
}

/// [`ts_oracle`] for a request holding per-run paths: each `volatile` string
/// (a temporary root) is recorded as a placeholder and put back on replay.
pub fn ts_oracle_volatile(mode: &str, input: &Value, volatile: &[&str]) -> Option<Value> {
    Some(recorded_oracle::answer_volatile(
        "wf-foundation-ts-oracle",
        "services/wellfriend-core-rs/crates/wf-foundation/tests/fixtures/ts-oracle.mjs",
        &[mode],
        &[("NODE_ENV", "test".to_owned())],
        input,
        volatile,
    ))
}

/// A private (`0700`) temporary directory.
pub fn private_dir() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}
