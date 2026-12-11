//! Read-only IMAPS intake for an isolated gateway mailbox. A retrieved
//! message grants no sender authority unless its delivery envelope verifies.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use serde::{Deserialize, Serialize};

use crate::contracts::digest;
use crate::mail::{Assertion, Cutoff, Policy};
use crate::store::{Result, read_optional_json, replace_json, sync_directory, write_json_new};
use crate::{RunError, Workspace};

const MAX_ENVELOPE: u32 = 6 << 20;
const MAX_EML: usize = 4 << 20;
const UID_WINDOW: u32 = 256;
const MAX_DELIVERIES: usize = 8;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    host: String,
    port: u16,
    account: String,
    mailbox: String,
    uid_validity: u32,
    #[serde(default)]
    start_after: u32,
    ca_file: PathBuf,
    password_file: PathBuf,
    gateway: String,
    recipient: String,
    allowed_senders: Vec<String>,
    gateway_key_file: PathBuf,
    #[serde(default)]
    pdf_attachments_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delivery {
    assertion: Assertion,
    signature_base64: String,
    eml_base64: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchCutoff {
    cutoff: Cutoff,
    signature_base64: String,
}

#[derive(Deserialize, Serialize)]
struct UidReceipt {
    uid: u32,
    disposition: String,
    occurrence: Option<u64>,
}

#[derive(Serialize)]
pub struct Progress {
    uid_validity: u32,
    after: u32,
    next_uid: u32,
    events: Vec<UidReceipt>,
}

#[cfg(feature = "http")]
impl Progress {
    pub(crate) fn has_backlog(&self) -> bool {
        self.after < self.next_uid.saturating_sub(1)
    }
}

pub fn sync(workspace: &Workspace, config: &Path) -> Result<Progress> {
    workspace.check_storage()?;
    workspace.check_erased()?;
    if fs::metadata(config)?.len() > 64 << 10 {
        return Err(invalid("mailbox configuration exceeds its size limit"));
    }
    let settings: Settings = crate::store::read_json(config)?;
    if settings.host.is_empty()
        || settings.host.len() > 253
        || settings.port == 0
        || settings.uid_validity == 0
        || settings.start_after == u32::MAX
        || settings.account.is_empty()
        || settings.account.len() > 254
        || settings.mailbox.is_empty()
        || settings.mailbox.len() > 256
        || settings
            .account
            .chars()
            .chain(settings.mailbox.chars())
            .any(char::is_control)
    {
        return Err(invalid(
            "mailbox settings are outside the isolated intake profile",
        ));
    }
    let scope = crate::runtime::Runtime::open(workspace)?.scope()?;
    let identity = digest(serde_json::to_vec(&(
        &scope,
        &settings.host,
        settings.port,
        &settings.account,
        &settings.mailbox,
        &settings.gateway,
        settings.uid_validity,
    ))?);
    let root = workspace.root().join("mail-sync").join(identity);
    fs::create_dir_all(&root)?;
    sync_directory(workspace.root())?;
    sync_directory(&workspace.root().join("mail-sync"))?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("sync.lock"))?;
    lock.lock()?;
    workspace.check_erased()?;
    let state = root.join("cursor.json");
    let mut after: u32 = read_optional_json(&state)?.unwrap_or(settings.start_after);

    let password = private_file(&settings.password_file, 4096)?;
    let password = std::str::from_utf8(&password)
        .map_err(|_| invalid("IMAP password file is not UTF-8"))?
        .trim_end_matches(['\r', '\n']);
    if password.is_empty() || password.chars().any(char::is_control) {
        return Err(invalid("IMAP password is missing or invalid"));
    }
    let secret = private_file(&settings.gateway_key_file, 1024)?;
    if secret.len() < 32 {
        return Err(invalid("mail gateway key requires at least 32 bytes"));
    }
    let senders: Vec<_> = settings
        .allowed_senders
        .iter()
        .map(String::as_str)
        .collect();
    let policy = Policy {
        gateway: &settings.gateway,
        recipient: &settings.recipient,
        allowed_senders: &senders,
        secret: &secret,
    };
    let mut client = imap::Client::new(connect(&settings)?);
    client
        .read_greeting()
        .map_err(|_| invalid("IMAP server greeting failed"))?;
    let mut session = client
        .login(&settings.account, password)
        .map_err(|_| invalid("IMAP account authentication failed"))?;
    let status = session
        .examine(&settings.mailbox)
        .map_err(|_| invalid("cannot open the dedicated mailbox read-only"))?;
    if status.uid_validity != Some(settings.uid_validity) {
        return Err(RunError::Conflict(
            "mailbox UIDVALIDITY changed; confirm the new epoch before importing".into(),
        ));
    }
    let next_uid = status
        .uid_next
        .filter(|uid| *uid != 0)
        .ok_or_else(|| invalid("mailbox did not return UIDNEXT"))?;
    if after >= next_uid {
        return Err(RunError::Conflict(
            "mailbox UIDNEXT moved behind its cursor".into(),
        ));
    }
    let mut events = Vec::new();
    let first = after + 1;
    let last = after.saturating_add(UID_WINDOW).min(next_uid - 1);
    if first <= last {
        let mut uids: Vec<_> = session
            .uid_search(format!("UID {first}:{last}"))
            .map_err(|_| invalid("IMAP UID reconciliation failed"))?
            .into_iter()
            .collect();
        if uids.iter().any(|uid| !(first..=last).contains(uid)) || uids.len() as u32 > UID_WINDOW {
            return Err(invalid("server returned UIDs outside the requested window"));
        }
        uids.sort_unstable();
        let exhausted = uids.len() <= MAX_DELIVERIES;
        for uid in uids.into_iter().take(MAX_DELIVERIES) {
            let record = root.join(format!("{uid:010}.json"));
            let event = if let Some(event) = read_optional_json::<UidReceipt>(&record)? {
                if event.uid != uid {
                    return Err(invalid("mailbox receipt UID mismatch"));
                }
                event
            } else {
                let fetches = session
                    .uid_fetch(
                        uid.to_string(),
                        format!("(UID BODY.PEEK[]<0.{}>)", MAX_ENVELOPE + 1),
                    )
                    .map_err(|_| invalid("IMAP read-only body fetch failed"))?;
                let mut matches = fetches.iter().filter(|entry| entry.uid == Some(uid));
                let body = matches
                    .next()
                    .and_then(|fetch| fetch.body())
                    .ok_or_else(|| {
                        RunError::Conflict(
                            "a reconciled UID disappeared before its body could be read".into(),
                        )
                    })?;
                if matches.next().is_some() {
                    return Err(invalid("IMAP UID returned ambiguous message bodies"));
                }
                let event = import(workspace, uid, body, &policy, settings.pdf_attachments_only)?;
                write_json_new(&record, &event)?;
                event
            };
            after = uid;
            replace_json(&state, &after)?;
            let queued = event.disposition == "cutoff_queued";
            events.push(event);
            if queued {
                break;
            }
        }
        if exhausted && !events.last().is_some_and(|event| event.disposition == "cutoff_queued") {
            after = last;
            replace_json(&state, &after)?;
        }
    }
    // The last committed watermark is authoritative if the connection drops.
    let _ = session.logout();
    Ok(Progress {
        uid_validity: settings.uid_validity,
        after,
        next_uid,
        events,
    })
}

fn import(
    workspace: &Workspace,
    uid: u32,
    body: &[u8],
    policy: &Policy<'_>,
    pdf_attachments_only: bool,
) -> Result<UidReceipt> {
    let ignored = |disposition: &str| UidReceipt {
        uid,
        disposition: disposition.into(),
        occurrence: None,
    };
    if body.len() > MAX_ENVELOPE as usize {
        return Ok(ignored("message_exceeds_mailbox_limit"));
    }
    let part = ocr_intake::eml::parse_part(body, 0);
    if !part.children.is_empty() {
        return Ok(ignored("not_a_gateway_delivery"));
    }
    if part.content_type == "application/vnd.doxray.cutoff+json" {
        let Ok(envelope) = serde_json::from_slice::<BatchCutoff>(&part.body) else {
            return Ok(ignored("invalid_gateway_cutoff"));
        };
        let Ok(signature) = STANDARD.decode(envelope.signature_base64) else {
            return Ok(ignored("invalid_gateway_signature"));
        };
        return match crate::mail::queue(workspace, &envelope.cutoff, &signature, policy) {
            Ok(_) => Ok(ignored("cutoff_queued")),
            Err(RunError::Invalid(_) | RunError::Conflict(_)) => {
                Ok(ignored("rejected_gateway_cutoff"))
            }
            Err(error) => Err(error),
        };
    }
    if part.content_type != "application/vnd.doxray.delivery+json" {
        return Ok(ignored("not_a_gateway_delivery"));
    }
    let envelope: Delivery = match serde_json::from_slice(&part.body) {
        Ok(envelope) => envelope,
        Err(_) => return Ok(ignored("invalid_gateway_envelope")),
    };
    let Some(signature) = STANDARD
        .decode(envelope.signature_base64)
        .ok()
        .filter(|value| value.len() == 32)
    else {
        return Ok(ignored("invalid_gateway_signature"));
    };
    let Some(bytes) = STANDARD
        .decode(envelope.eml_base64)
        .ok()
        .filter(|value| value.len() <= MAX_EML)
    else {
        return Ok(ignored("invalid_gateway_message"));
    };
    let Some(receipt) = crate::mail::admit_mailbox(
        workspace, &bytes, &envelope.assertion, &signature, policy, pdf_attachments_only,
    )?
    else {
        return Ok(ignored("rejected_gateway_delivery"));
    };
    Ok(UidReceipt {
        uid,
        disposition: "admitted".into(),
        occurrence: Some(receipt.occurrence),
    })
}

fn private_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    if !path.is_absolute() || !metadata.is_file() || metadata.len() > limit {
        return Err(invalid(
            "mailbox credential requires an absolute, bounded regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(invalid("mailbox credential must be private to its owner"));
        }
    }
    let mut data = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err(invalid("mailbox credential exceeds its byte limit"));
    }
    Ok(data)
}

fn connect(
    settings: &Settings,
) -> Result<Bounded<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>> {
    let domain = ServerName::try_from(settings.host.clone())
        .map_err(|_| invalid("invalid IMAPS TLS server name"))?;
    let mut roots = rustls::RootCertStore::empty();
    let file = File::open(&settings.ca_file)?;
    if !settings.ca_file.is_absolute() || file.metadata()?.len() > 256 << 10 {
        return Err(invalid("IMAPS CA bundle is outside its file profile"));
    }
    for cert in CertificateDer::pem_reader_iter(file) {
        roots
            .add(cert.map_err(io::Error::other)?)
            .map_err(io::Error::other)?;
    }
    if roots.is_empty() {
        return Err(invalid("IMAPS CA bundle is empty"));
    }
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(io::Error::other)?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let timeout = Duration::from_secs(15);
    let tcp = (settings.host.as_str(), settings.port)
        .to_socket_addrs()?
        .take(4)
        .find_map(|address| TcpStream::connect_timeout(&address, timeout).ok())
        .ok_or_else(|| invalid("cannot connect to the IMAPS endpoint"))?;
    tcp.set_read_timeout(Some(timeout))?;
    tcp.set_write_timeout(Some(timeout))?;
    let connection =
        rustls::ClientConnection::new(Arc::new(tls), domain).map_err(io::Error::other)?;
    Ok(Bounded {
        stream: rustls::StreamOwned::new(connection, tcp),
        bytes: 56 << 20,
        deadline: Instant::now() + Duration::from_secs(45),
    })
}

struct Bounded<T> {
    stream: T,
    bytes: usize,
    deadline: Instant,
}

impl<T> Bounded<T> {
    fn check_deadline(&self) -> io::Result<()> {
        if Instant::now() >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "bounded IMAP session timed out",
            ));
        }
        Ok(())
    }
}

impl<T: Read> Read for Bounded<T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.check_deadline()?;
        if self.bytes == 0 {
            return Err(io::Error::other("bounded IMAP receive budget exhausted"));
        }
        let capacity = self.bytes.min(buffer.len());
        let read = self.stream.read(&mut buffer[..capacity])?;
        self.bytes -= read;
        Ok(read)
    }
}

impl<T: Write> Write for Bounded<T> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.check_deadline()?;
        self.stream.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.check_deadline()?;
        self.stream.flush()
    }
}

fn invalid(message: &str) -> RunError {
    RunError::Invalid(message.into())
}
