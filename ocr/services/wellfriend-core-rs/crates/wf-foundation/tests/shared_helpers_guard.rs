//! RC2-2 guard: the envelope key-service client and Node's lenient base64
//! decoder exist once, in `wf_foundation::envelope`. Domain crates that grew
//! private copies diverged from TypeScript (strict base64 that returned no
//! bytes for input `Buffer.from` accepts, key-service configuration parsing
//! that rejected `1e3`, contexts re-shaped before hashing).
//!
//! RC2-4 guard: the canonical object store (registration, verification,
//! audit/outbox rows and envelope encryption) exists once, in
//! `wf_foundation::canonical_object`; three private ports had drifted from
//! `canonical-object.ts`.
//!
//! RC2-8 guard: public origins (`configuredPublicAppOrigin`,
//! `configuredPlatformPublicOrigin`) are read from the environment once, in
//! `wf_foundation::origins`.
//!
//! RC2-9 guard: the public-hostname check of `public-url-safety.cjs` exists
//! once, in `wf_foundation::url_safety`.
//!
//! RC2-11 guard: JavaScript value semantics (`wf_foundation::js`), e-mail
//! rendering (`wf_foundation::email`), `canonicalJson`/`documentAuditHash`
//! (`wf_foundation::canonical_evidence`) and the signed tool policy context
//! (`wf_foundation::policy_context`) exist once. The private copies had
//! drifted: two `decodeURIComponent` ports accepted `%+1`, one audit hash
//! skipped the malformed-previous-hash check, one `localeCompare` was an
//! ASCII approximation and one policy context skipped the schema checks.
//!
//! QF-2210 guard: the e-mail components (details table, button, code panel,
//! callout) exist once, in `wf_foundation::email::ui`.
//!
//! RC2-15 guard: SMTP delivery (`sendWellfriendMail`, the pooled transport)
//! exists once, in `wf_foundation::mail`.
//!
//! RC2-16 guard: Node's `path.resolve`, the `statfs` free-space read and
//! `randomBytes(n).toString("base64url")` exist once, in
//! `wf_foundation::paths` and `wf_foundation::ids`.
//!
//! RC2-18 guard: `Request.formData()` (`wf_foundation::multipart`) and the
//! realtime pub/sub helpers (`wf_foundation::realtime`) exist once; Session 3
//! asked for both in RC3-15.
//!
//! RC2-13 guard: the moderation (IP and device ban) and legal-acceptance
//! reads exist once, in `wf_foundation::moderation` and `wf_foundation::legal`.
//!
//! RC1-73 guard: the pdf-lib writer (object serialisation, pako's deflate,
//! `PNG.load`, `PDFHexString.fromText` and the standard-font metrics) exists
//! once, in `wf_foundation::pdf`.

use std::path::{Path, PathBuf};

/// Source text that only `wf-foundation` may contain.
const FOUNDATION_ONLY: [(&str, &str); 45] = [
    (
        "\"root-controlled-unix-v1\"",
        "a private root-controlled key-service client; use wf_foundation::envelope",
    ),
    (
        "fn node_base64_decode",
        "a private Buffer.from(…, \"base64\") decoder; use wf_foundation::envelope::node_base64_decode",
    ),
    (
        "fn decode_lenient",
        "a private Buffer.from(…, \"base64\") decoder; use wf_foundation::envelope::node_base64_decode",
    ),
    (
        "UnixStream::connect",
        "a private Unix-socket client; the envelope key service lives in wf_foundation::envelope",
    ),
    (
        "INSERT INTO \"StorageObject\" (",
        "a private canonical object registration; use wf_foundation::canonical_object",
    ),
    (
        "INSERT INTO \"StorageObjectAuditEvent\"",
        "a private recordStorageAuditAndOutbox; use wf_foundation::canonical_object::record_storage_audit_and_outbox",
    ),
    (
        "INSERT INTO \"StorageDualWriteAttempt\"",
        "a private dual-write registration; use wf_foundation::canonical_object (local_resource)",
    ),
    (
        "registration exists but is not verified",
        "a private writeCanonicalStorageObject; use wf_foundation::canonical_object",
    ),
    (
        "Aes256Gcm",
        "private AES-GCM envelope code; use wf_foundation::envelope (encrypt/decrypt_object_bytes_json)",
    ),
    (
        "\"APP_URL\"",
        "a private public-URL environment chain; use wf_foundation::origins (app_url, public_app_origin)",
    ),
    (
        "\"NEXT_PUBLIC_APP_URL\"",
        "a private public-URL environment chain; use wf_foundation::origins (app_url, development_app_url)",
    ),
    (
        "\"WELLFRIEND_PLATFORM_PUBLIC_ORIGIN\"",
        "a private configuredPlatformPublicOrigin; use wf_foundation::origins::platform_public_origin",
    ),
    (
        "public-url-safety.cjs",
        "a private port of public-url-safety.cjs; use wf_foundation::url_safety",
    ),
    (
        "(b == 18 || b == 19",
        "a private isPrivateIPv4; use wf_foundation::url_safety::is_private_address",
    ),
    (
        "fn is_js_whitespace",
        "a private String#trim; use wf_foundation::js::trim",
    ),
    (
        "fn number_to_string",
        "a private Number#toString; use wf_foundation::js::number_to_string",
    ),
    (
        "fn decode_uri_component(",
        "a private decodeURIComponent; use wf_foundation::js::decode_uri_component",
    ),
    (
        "fn locale_compare",
        "a private localeCompare; use wf_foundation::js::locale_compare (ICU root collation)",
    ),
    (
        "Previous audit hash is malformed.",
        "a private documentAuditHash; use wf_foundation::canonical_evidence::document_audit_hash",
    ),
    (
        "wf-mail-card",
        "a private renderWellfriendEmail; use wf_foundation::email::render",
    ),
    (
        "<table class=\"wf-details",
        "a private e-mail details table; use wf_foundation::email::ui::details (QF-2210)",
    ),
    (
        "<v:roundrect",
        "a private e-mail button; use the layout action or wf_foundation::email::ui::button (QF-2210)",
    ),
    (
        "<v:rect",
        "a private e-mail button; use the layout action or wf_foundation::email::ui::button (QF-5540)",
    ),
    (
        "<table class=\"wf-code",
        "a private e-mail code panel; use the layout code or wf_foundation::email::ui::code_block (QF-2210)",
    ),
    (
        "class=\"wf-sheet",
        "a private copy of the e-mail sheet; use wf_foundation::email::render (QF-5540)",
    ),
    (
        "<td class=\"wf-notice",
        "a private e-mail callout; use wf_foundation::email::ui::notice (QF-2210)",
    ),
    (
        "tool_policy_context_v1",
        "a private createSignedToolPolicyContext; use wf_foundation::policy_context::sign",
    ),
    (
        "FROM \"UserIpBan\"",
        "a private IP-ban lookup; use wf_foundation::moderation::block (or Ctx::moderation_block_for_request)",
    ),
    (
        "FROM \"UserDeviceBan\"",
        "a private device-ban lookup; use wf_foundation::moderation::block",
    ),
    (
        "wellfriend-device-ban:",
        "a private deviceFingerprintForUserAgent; use wf_foundation::moderation::device_fingerprint",
    ),
    (
        "SELECT \"policyType\", version FROM \"LegalPolicyDocument\"",
        "a private hasRequiredLegalAcceptance (the published required-policy read); use wf_foundation::legal::has_required_acceptance",
    ),
    (
        "session_id: String::new(),",
        "a hand-built CurrentUser for a stored user; use wf_foundation::identity::stored_user",
    ),
    (
        "AsyncSmtpTransport",
        "a private SMTP sender; use wf_foundation::mail (send_wellfriend_mail, MailTransport, send_with_transport)",
    ),
    (
        "Component::ParentDir",
        "a private path.resolve; use wf_foundation::paths::resolve",
    ),
    (
        "libc::statfs(",
        "a private statfs reader; use wf_foundation::paths::available_bytes",
    ),
    (
        "fn parse_multipart(",
        "a private undici multipart parser; use wf_foundation::multipart",
    ),
    (
        "fn form_data_get(",
        "a private Request.formData() reader; use wf_foundation::multipart::form_data_get",
    ),
    (
        "fn extract_mime_type(",
        "a private Fetch MIME-type extraction; use wf_foundation::multipart::extract_mime_type",
    ),
    (
        "fn safe_segment(value: &str) -> String",
        "a private realtime channel segment rule; use wf_foundation::realtime::safe_segment",
    ),
    (
        "fn random_base64url",
        "a private randomBytes(n).toString(\"base64url\"); use wf_foundation::ids::random_base64url",
    ),
    (
        "Hopding/pdf-lib",
        "a private pdf-lib writer; render through wf_foundation::pdf (Document)",
    ),
    (
        "compress2(",
        "a private pako.deflate; use wf_foundation::pdf::deflate::deflate",
    ),
    (
        "png::Transformations::EXPAND",
        "a private pdf-lib PNG.load; use wf_foundation::pdf::png::decode",
    ),
    (
        "String::from(\"<FEFF\")",
        "a private PDFHexString.fromText; use wf_foundation::pdf::hex_text",
    ),
    (
        "1015, 667, 667, 722",
        "private Helvetica metrics; use wf_foundation::pdf::standard_fonts (generated by scripts/core-rs/pdf-standard-fonts.mjs)",
    ),
];

/// Declared exceptions: one marker in one file, each with the ledger entry
/// that records why it is not a copy. Every other occurrence still fails.
///
/// wf-ops (QF-2123) is the deploy's own operations CLI: built first by
/// scripts/deploy-production-remote.sh with few and small dependencies, it
/// cannot take wf-foundation (sqlx, the object-storage SDK, ICU), and its
/// helpers are byte-for-byte ports of the shell scripts' Python and Node one-
/// liners (scripts/wf-ops-parity-tests.mjs). Env names in it are keys of the
/// env files it reads or writes, never the running process's origin.
const DECLARED: [(&str, &str, &str); 24] = [
    (
        "wf-work/src/security.rs",
        "FROM \"UserIpBan\"",
        "QF-3093: the Security & Compliance workspace overview counts active bans for a tile; it never decides whether a request is blocked",
    ),
    (
        "wf-work/src/security.rs",
        "FROM \"UserDeviceBan\"",
        "QF-3093: the Security & Compliance workspace overview counts active bans for a tile; it never decides whether a request is blocked",
    ),
    (
        "wf-core-bin/examples/editor_dev_server.rs",
        "INSERT INTO \"StorageObject\" (",
        "QF-2640: the PDF editor's local dev server (an example, never built into a release) seeds fixture PDFs into a throwaway database",
    ),
    (
        "wf-envelope-key-service/src/service.rs",
        "\"root-controlled-unix-v1\"",
        "QF-2120: the key service itself (the server side of the protocol), not a client",
    ),
    (
        "wf-envelope-key-service/src/service.rs",
        "Aes256Gcm",
        "QF-2120: the key service wraps data keys under the root key; object encryption stays in wf_foundation::envelope",
    ),
    (
        "wf-envelope-key-service/src/server.rs",
        "UnixStream::connect",
        "QF-2120: the key service refuses to replace an answering socket and probes itself (--health-check)",
    ),
    (
        "wf-platform-server/src/main.rs",
        "\"WELLFRIEND_PLATFORM_PUBLIC_ORIGIN\"",
        "RC3-2: the Go platform's start-up configuration (its own fallback to https://wellfriend.dev), ported from Go (its specification)",
    ),
    (
        "wf-platform-server/src/bin/wf-platform-worker.rs",
        "\"WELLFRIEND_PLATFORM_PUBLIC_ORIGIN\"",
        "RC3-2: the Go platform worker's start-up configuration, ported from Go (its specification)",
    ),
    (
        "wf-platform-server/src/main.rs",
        "\"NEXT_PUBLIC_APP_URL\"",
        "RC3-2: the Go platform's start-up fallback for its public origin, ported from Go",
    ),
    (
        "wf-platform-server/src/bin/wf-platform-worker.rs",
        "\"NEXT_PUBLIC_APP_URL\"",
        "RC3-2: the Go platform worker's start-up fallback for its public origin, ported from Go",
    ),
    (
        "wf-ops/src/public_env.rs",
        "\"NEXT_PUBLIC_APP_URL\"",
        "QF-2129: public-build-env copies the key from the build's env file into public-env.json (dotenv's rules), not the runtime origin",
    ),
    (
        "wf-ops/src/ops.rs",
        "\"APP_URL\"",
        "QF-2123: mcp-env reads the web env file's origin chain to write the MCP unit's env file (write-mcp-env.py)",
    ),
    (
        "wf-ops/src/ops.rs",
        "\"NEXT_PUBLIC_APP_URL\"",
        "QF-2123: the same mcp-env origin chain, read from the web env file",
    ),
    (
        "wf-ops/src/ops.rs",
        "\"WELLFRIEND_PLATFORM_PUBLIC_ORIGIN\"",
        "QF-2123: mcp-env and webhook-env write this key into the units' env files",
    ),
    (
        "wf-ops/src/core_rs_env.rs",
        "\"APP_URL\"",
        "QF-2123: a key the core and lifecycle env files carry (the deploy kit's key lists), not a read",
    ),
    (
        "wf-ops/src/core_rs_env.rs",
        "\"NEXT_PUBLIC_APP_URL\"",
        "QF-2123: a key the core and lifecycle env files carry (the deploy kit's key lists), not a read",
    ),
    (
        "wf-ops/src/core_rs_env.rs",
        "\"WELLFRIEND_PLATFORM_PUBLIC_ORIGIN\"",
        "QF-2123: a key the core and runtime-worker env files carry (the deploy kit's key lists), not a read",
    ),
    (
        "wf-ops/src/web_artifact.rs",
        "\"NEXT_PUBLIC_APP_URL\"",
        "QF-2123: the public-env.json fixture of web-artifact's unit tests (data, not a read)",
    ),
    (
        "wf-esign/src/client.rs",
        "UnixStream::connect",
        "QF-6501: the client of the signing key service (wellfriend-signing-key-service), not the envelope key service",
    ),
    (
        "wf-signing-key-service/src/lib.rs",
        "UnixStream::connect",
        "QF-6501: the signing key service probes its own socket before binding and answers --health-check; not the envelope key service",
    ),
    (
        "wf-ops/src/pgwire.rs",
        "UnixStream::connect",
        "QF-2133: PostgreSQL's local socket for the migration history (libpq's host=/dir), not the envelope key service",
    ),
    (
        "wf-ops/src/migrate.rs",
        "fn locale_compare",
        "QF-2133: Prisma's migration-directory order (ASCII names) without the ICU collator wf-ops cannot carry",
    ),
    (
        "wf-ops/src/misc.rs",
        "fn node_base64_decode",
        "QF-2123: `key check-32`'s Buffer.from(…, \"base64\") length check, the same rules as the foundation's, without its dependencies",
    ),
    (
        "wf-ops/src/smoke_corpus.rs",
        "Component::ParentDir",
        "QF-2123: `smoke-corpus verify`'s path.resolve of corpus entries, without the foundation's dependencies",
    ),
];

/// Every Rust and SQL file of a crate except its tests: code moved out of
/// `src/` (for example into `sql/`) is still the crate's code.
pub(crate) fn crate_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if path.is_dir() {
            if name == "tests" || name == "target" || name.starts_with('.') {
                continue;
            }
            crate_sources(&path, out);
        } else if path
            .extension()
            .is_some_and(|ext| ext == "rs" || ext == "sql")
        {
            out.push(path);
        }
    }
}

#[test]
fn domain_crates_do_not_reimplement_foundation_envelope_helpers() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut violations = Vec::new();
    let mut used = Vec::new();
    for entry in std::fs::read_dir(crates).unwrap() {
        let crate_dir = entry.unwrap().path();
        if crate_dir
            .file_name()
            .is_some_and(|name| name == "wf-foundation")
        {
            continue;
        }
        let mut files = Vec::new();
        crate_sources(&crate_dir, &mut files);
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let relative = file
                .strip_prefix(crates)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            for (needle, why) in FOUNDATION_ONLY {
                if !text.contains(needle) {
                    continue;
                }
                if let Some(declared) = DECLARED
                    .iter()
                    .find(|(path, marker, _)| *path == relative && *marker == needle)
                {
                    used.push((declared.0, declared.1));
                    continue;
                }
                violations.push(format!("{}: `{needle}` — {why}", file.display()));
            }
        }
    }
    assert!(violations.is_empty(), "{}", violations.join("\n"));
    // A declared exception that no longer matches must be removed, so the
    // list cannot silently cover a future copy.
    for (path, marker, _) in DECLARED {
        assert!(
            used.contains(&(path, marker)),
            "stale declared exception: {path} `{marker}`"
        );
    }
}

/// Declared pooled process-wide clients: one file each, with the ledger entry
/// that records why; a declaration that no longer matches fails.
const POOL_DECLARED: [(&str, &str); 0] = [];

/// RC2-5: a process-wide HTTP client must not keep idle connections. A pooled
/// connection belongs to the Tokio runtime that opened it; reusing it from
/// another runtime (every `#[tokio::test]` has its own) fails the request.
#[test]
fn process_wide_http_clients_do_not_pool_idle_connections() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut violations = Vec::new();
    let mut used = Vec::new();
    for entry in std::fs::read_dir(crates).unwrap() {
        let src = entry.unwrap().path().join("src");
        if !src.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        crate_sources(&src, &mut files);
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let shared = text.contains("OnceLock<reqwest::Client>")
                || text.contains("LazyLock<reqwest::Client>")
                || text.contains("OnceCell<reqwest::Client>");
            if shared && !text.contains("pool_max_idle_per_host(0)") {
                let relative = file
                    .strip_prefix(crates)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                if let Some(declared) = POOL_DECLARED.iter().find(|(path, _)| *path == relative) {
                    used.push(declared.0);
                    continue;
                }
                violations.push(file.display().to_string());
            }
        }
    }
    assert!(
        violations.is_empty(),
        "process-wide reqwest clients must set pool_max_idle_per_host(0):\n{}",
        violations.join("\n")
    );
    for (path, _) in POOL_DECLARED {
        assert!(used.contains(&path), "stale declared pooled client: {path}");
    }
}
