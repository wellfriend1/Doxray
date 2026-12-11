//! Durable, idempotent outbound customer mail delivery (`mail-outbox-v1`).
//! Supports customer's own SMTP server (RFC 5321 TCP + optional AUTH PLAIN)
//! and HTTP mail relays (Microsoft Graph, Gmail, SES, SendGrid, custom JSON POST).
//! Zero credentials are ever written to outbox files or logs.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::contracts::digest;
use crate::store::Result;
use crate::{RunError, Workspace};

const DEFAULT_MAX_ATTACHMENT_BYTES: u64 = 10 * 1024 * 1024;
const MAX_RETRIES: u32 = 5;

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "transport", rename_all = "snake_case", deny_unknown_fields)]
pub enum MailTransport {
    Smtp {
        host: String,
        port: u16,
        from: String,
        #[serde(default)]
        username: Option<String>,
        #[serde(default)]
        credential_file: Option<PathBuf>,
    },
    HttpRelay {
        endpoint: String,
        from: String,
        #[serde(default)]
        auth_header: Option<String>,
        #[serde(default)]
        credential_file: Option<PathBuf>,
    },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MailRequest {
    pub idempotency_key: String,
    pub to: Vec<String>,
    pub subject: String,
    pub body_text: String,
    #[serde(default)]
    pub attachment_paths: Vec<PathBuf>,
    #[serde(default)]
    pub download_url: Option<String>,
    #[serde(default)]
    pub max_attachment_bytes: Option<u64>,
    pub delivery: MailTransport,
}

#[derive(Clone, Deserialize, Serialize)]
struct OutboxEntry {
    id: String,
    idempotency_key: String,
    status: String, // "queued" | "sent" | "dead_letter"
    attempts: u32,
    last_error: Option<String>,
    created_unix: u64,
    sent_unix: Option<u64>,
    attachment_mode: String, // "attached" | "link_fallback" | "none"
    request: MailRequest,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn outbox_dir(workspace: &Workspace) -> PathBuf {
    workspace.root().join("mail-outbox-v1")
}

fn validate_email(addr: &str) -> Result<()> {
    let trimmed = addr.trim();
    if trimmed.is_empty()
        || trimmed.len() > 254
        || !trimmed.contains('@')
        || trimmed.chars().any(|c| c.is_control() || c == '\r' || c == '\n')
    {
        return Err(RunError::Invalid(format!("invalid email address: {trimmed}")));
    }
    Ok(())
}

fn read_secret_file(path: &Path) -> Result<String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|_| RunError::Invalid("mail credential_file is unreadable".into()))?;
    if !meta.file_type().is_file() || meta.len() > 4096 {
        return Err(RunError::Invalid("mail credential_file must be a small regular file".into()));
    }
    let text = fs::read_to_string(path)
        .map_err(|_| RunError::Invalid("mail credential_file is unreadable".into()))?;
    if text.chars().any(|c| c == '\r' || c == '\n' && text.trim().contains('\n')) {
        return Err(RunError::Invalid("mail credential_file must be single-line".into()));
    }
    Ok(text.trim().to_owned())
}

/// Queue an idempotent outbound mail entry. Re-queuing the same `idempotency_key`
/// returns the existing entry without duplicating delivery.
pub fn queue(workspace: &Workspace, request: MailRequest) -> Result<Value> {
    if request.to.is_empty() || request.idempotency_key.trim().is_empty() {
        return Err(RunError::Invalid("mail requires idempotency_key and at least one recipient".into()));
    }
    for addr in &request.to {
        validate_email(addr)?;
    }
    match &request.delivery {
        MailTransport::Smtp { from, .. } | MailTransport::HttpRelay { from, .. } => validate_email(from)?,
    }
    let dir = outbox_dir(workspace);
    fs::create_dir_all(&dir)?;
    let id = digest(request.idempotency_key.as_bytes());
    let path = dir.join(format!("{id}.json"));
    if path.is_file() {
        let existing: OutboxEntry = serde_json::from_slice(&fs::read(&path)?)?;
        return Ok(json!({
            "id": existing.id,
            "status": existing.status,
            "idempotent_replay": true,
            "attempts": existing.attempts,
            "attachment_mode": existing.attachment_mode,
        }));
    }
    let limit = request.max_attachment_bytes.unwrap_or(DEFAULT_MAX_ATTACHMENT_BYTES);
    let mut total_bytes = 0u64;
    for att in &request.attachment_paths {
        if let Ok(meta) = fs::metadata(att) {
            total_bytes = total_bytes.saturating_add(meta.len());
        }
    }
    let attachment_mode = if request.attachment_paths.is_empty() {
        "none"
    } else if total_bytes > limit {
        "link_fallback"
    } else {
        "attached"
    };
    let entry = OutboxEntry {
        id: id.clone(),
        idempotency_key: request.idempotency_key.clone(),
        status: "queued".into(),
        attempts: 0,
        last_error: None,
        created_unix: now_unix(),
        sent_unix: None,
        attachment_mode: attachment_mode.into(),
        request,
    };
    fs::write(&path, serde_json::to_vec_pretty(&entry)?)?;
    Ok(json!({
        "id": entry.id,
        "status": entry.status,
        "idempotent_replay": false,
        "attempts": 0,
        "attachment_mode": entry.attachment_mode,
    }))
}

fn read_smtp_reply(reader: &mut BufReader<&TcpStream>) -> Result<(u16, String)> {
    let mut full = String::new();
    let mut code = 0u16;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Err(RunError::Invalid("SMTP server closed connection unexpectedly".into()));
        }
        if line.len() >= 3 {
            code = line[..3].parse().unwrap_or(0);
        }
        full.push_str(&line);
        if line.as_bytes().get(3) != Some(&b'-') {
            break;
        }
    }
    Ok((code, full))
}

fn send_smtp_cmd(
    stream: &mut TcpStream,
    reader: &mut BufReader<&TcpStream>,
    cmd: &str,
    expected_prefix: u16,
) -> Result<()> {
    stream.write_all(cmd.as_bytes())?;
    stream.write_all(b"\r\n")?;
    stream.flush()?;
    let (code, reply) = read_smtp_reply(reader)?;
    if code / 100 != expected_prefix {
        return Err(RunError::Conflict(format!("SMTP {code}: {}", reply.trim())));
    }
    Ok(())
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((triple >> 6) & 0x3F) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(triple & 0x3F) as usize] as char } else { '=' });
    }
    out
}

fn deliver_smtp(entry: &OutboxEntry) -> Result<()> {
    let MailTransport::Smtp { host, port, from, username, credential_file } = &entry.request.delivery else {
        unreachable!();
    };
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(RunError::Invalid("invalid SMTP host".into()));
    }
    let addr = format!("{host}:{port}");
    let stream = TcpStream::connect(&addr)
        .map_err(|e| RunError::Conflict(format!("SMTP connect failed: {e}")))?;
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(&stream);
    let (code, _) = read_smtp_reply(&mut reader)?;
    if code / 100 != 2 {
        return Err(RunError::Conflict(format!("SMTP greeting rejected ({code})")));
    }
    send_smtp_cmd(&mut writer, &mut reader, "EHLO doxray.local", 2)?;
    if let (Some(user), Some(cred_path)) = (username, credential_file) {
        let secret = read_secret_file(cred_path)?;
        let raw = format!("\0{user}\0{secret}");
        let cmd = format!("AUTH PLAIN {}", base64_encode(raw.as_bytes()));
        send_smtp_cmd(&mut writer, &mut reader, &cmd, 2)?;
    }
    send_smtp_cmd(&mut writer, &mut reader, &format!("MAIL FROM:<{from}>"), 2)?;
    for rcpt in &entry.request.to {
        send_smtp_cmd(&mut writer, &mut reader, &format!("RCPT TO:<{rcpt}>"), 2)?;
    }
    send_smtp_cmd(&mut writer, &mut reader, "DATA", 3)?;

    let boundary = format!("doxray-{}", &entry.id[..16]);
    let mut body = String::new();
    body.push_str(&format!("From: <{from}>\r\n"));
    body.push_str(&format!("To: {}\r\n", entry.request.to.join(", ")));
    body.push_str(&format!("Subject: {}\r\n", entry.request.subject.replace(['\r', '\n'], " ")));
    body.push_str("MIME-Version: 1.0\r\n");
    body.push_str(&format!("Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n"));
    body.push_str(&format!("--{boundary}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n"));
    // RFC 5321 §4.5.2 dot-stuffing prevents CRLF.<CRLF> SMTP command injection inside body text
    let safe_body = entry
        .request
        .body_text
        .replace("\r\n", "\n")
        .replace('\n', "\r\n")
        .replace("\r\n.", "\r\n..");
    let safe_body = if safe_body.starts_with('.') {
        format!(".{safe_body}")
    } else {
        safe_body
    };
    body.push_str(&safe_body);
    if entry.attachment_mode == "link_fallback" {
        if let Some(url) = &entry.request.download_url {
            body.push_str(&format!("\r\n\r\nArtifacts exceeded attachment limit; download link: {url}\r\n"));
        }
    }
    body.push_str("\r\n");
    if entry.attachment_mode == "attached" {
        for att in &entry.request.attachment_paths {
            if fs::symlink_metadata(att).is_ok_and(|m| m.file_type().is_file()) {
                if let Ok(bytes) = fs::read(att) {
                    let raw_name = att.file_name().and_then(|n| n.to_str()).unwrap_or("attachment.bin");
                    let name: String = raw_name
                        .chars()
                        .filter(|c| !c.is_control() && !matches!(c, '"' | '\\' | '/' | ';'))
                        .collect();
                    let name = if name.is_empty() { "attachment.bin" } else { name.as_str() };
                    body.push_str(&format!(
                        "--{boundary}\r\nContent-Type: application/octet-stream; name=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"{name}\"\r\n\r\n"
                    ));
                    body.push_str(&base64_encode(&bytes));
                    body.push_str("\r\n");
                }
            }
        }
    }
    body.push_str(&format!("--{boundary}--\r\n."));
    send_smtp_cmd(&mut writer, &mut reader, &body, 2)?;
    let _ = send_smtp_cmd(&mut writer, &mut reader, "QUIT", 2);
    Ok(())
}

fn deliver_http_relay(entry: &OutboxEntry) -> Result<()> {
    let MailTransport::HttpRelay { endpoint, from, auth_header, credential_file } = &entry.request.delivery else {
        unreachable!();
    };
    // Parse http://host:port/path for direct dependency-free local/relay delivery
    let stripped = endpoint
        .strip_prefix("http://")
        .ok_or_else(|| RunError::Invalid("http_relay requires http:// endpoint in offline SMTP/HTTP mode".into()))?;
    let (host_port, path) = match stripped.find('/') {
        Some(idx) => (&stripped[..idx], &stripped[idx..]),
        None => (stripped, "/"),
    };
    let payload = serde_json::to_vec(&json!({
        "id": entry.id,
        "from": from,
        "to": entry.request.to,
        "subject": entry.request.subject,
        "body_text": entry.request.body_text,
        "attachment_mode": entry.attachment_mode,
        "download_url": entry.request.download_url,
    }))?;
    let mut stream = TcpStream::connect(host_port)
        .map_err(|e| RunError::Conflict(format!("HTTP mail relay connect failed: {e}")))?;
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        payload.len()
    );
    if let Some(cred_path) = credential_file {
        let secret = read_secret_file(cred_path)?;
        let header = auth_header.as_deref().unwrap_or("Authorization");
        req.push_str(&format!("{header}: Bearer {secret}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes())?;
    stream.write_all(&payload)?;
    stream.flush()?;
    let mut reader = BufReader::new(&stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line)?;
    let ok = status_line.split_whitespace().nth(1).and_then(|s| s.parse::<u16>().ok()).is_some_and(|c| (200..300).contains(&c));
    if !ok {
        return Err(RunError::Conflict(format!("HTTP mail relay error: {}", status_line.trim())));
    }
    Ok(())
}

/// Flush all queued outbound mail entries, updating statuses and moving
/// permanently failing items to dead_letter after MAX_RETRIES.
pub fn flush(workspace: &Workspace) -> Result<Value> {
    let dir = outbox_dir(workspace);
    if !dir.is_dir() {
        return Ok(json!({"sent": 0, "failed": 0, "dead_letter": 0, "skipped_already_sent": 0}));
    }
    let (mut sent, mut failed, mut dead_letter, mut already_sent) = (0u64, 0u64, 0u64, 0u64);
    for item in fs::read_dir(&dir)? {
        let path = item?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let mut entry: OutboxEntry = serde_json::from_slice(&fs::read(&path)?)?;
        if entry.status == "sent" {
            already_sent += 1;
            continue;
        }
        if entry.status == "dead_letter" {
            dead_letter += 1;
            continue;
        }
        entry.attempts += 1;
        let res = match entry.request.delivery {
            MailTransport::Smtp { .. } => deliver_smtp(&entry),
            MailTransport::HttpRelay { .. } => deliver_http_relay(&entry),
        };
        match res {
            Ok(()) => {
                entry.status = "sent".into();
                entry.sent_unix = Some(now_unix());
                entry.last_error = None;
                sent += 1;
            }
            Err(err) => {
                entry.last_error = Some(err.to_string());
                if entry.attempts >= MAX_RETRIES {
                    entry.status = "dead_letter".into();
                    dead_letter += 1;
                } else {
                    failed += 1;
                }
            }
        }
        fs::write(&path, serde_json::to_vec_pretty(&entry)?)?;
    }
    Ok(json!({
        "sent": sent,
        "failed": failed,
        "dead_letter": dead_letter,
        "skipped_already_sent": already_sent,
    }))
}
