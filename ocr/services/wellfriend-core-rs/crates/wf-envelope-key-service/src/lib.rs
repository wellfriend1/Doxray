//! Root-controlled envelope key service (`wellfriend-envelope-key-service`).
//!
//! It owns the root keys under `/etc/wellfriend/envelope-keys` and wraps and
//! unwraps 32-byte document data keys for local clients over a Unix socket
//! (`/run/wellfriend-envelope-key-service/service.sock`, mode 0660, group
//! `wellfriend-envelope-clients`). The persisted protocol is the one of the
//! original Node service (`scripts/fixtures/legacy-envelope-key-service.mjs`):
//!
//! - one newline-terminated JSON request per connection (at most 32 KiB), one
//!   newline-terminated JSON response, then the connection closes;
//! - `{"version":1,"id":..,"operation":"health"|"wrap"|"unwrap",..}`;
//! - key references `root-controlled:r<revision>:<sha256 hex of the context>`;
//! - wrapped keys `base64(IV(12) || tag(16) || AES-256-GCM ciphertext(32))`
//!   with the raw SHA-256 of the canonical context JSON as additional data.
//!
//! The canonical context bytes are JavaScript's `JSON.stringify` of the
//! key-sorted context, so envelopes written by the Node service decrypt here
//! and envelopes written here decrypt under Node (`tests/node_interop.rs`).
//!
//! The service has no HTTP, database, interpreter or subprocess dependency.

pub mod custody;
pub mod json;
#[cfg(unix)]
pub mod server;
pub mod service;

pub use service::{
    ErrorBody, FAILURE_MESSAGE, MAX_REQUEST_BYTES, Options, Random, Response, ResultValue, Service,
    ServiceError, failure, invalid_request,
};

/// Printed by `--version`; the installer refuses any other identity.
pub const VERSION_IDENTITY: &str = "wellfriend-envelope-key-service/rust-v1";
/// Printed on stdout once the socket accepts connections.
pub const READY_LINE: &str = "wellfriend-envelope-key-service ready";
pub const DEFAULT_SOCKET: &str = "/run/wellfriend-envelope-key-service/service.sock";
pub const DEFAULT_KEY_DIRECTORY: &str = "/etc/wellfriend/envelope-keys";
