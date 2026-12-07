//! SMTP delivery with the rules of `src/lib/email/mail.ts` and
//! `src/lib/email/sanitize.ts`: the same configuration variables and
//! defaults, the same validation order and result codes, the same envelope
//! (`MAIL FROM` is the SMTP user, one `RCPT TO` per message), `From`,
//! `Sender`, `Reply-To`, `To`, `Subject`, a text and an HTML alternative,
//! attachments and a nodemailer-shaped `Message-ID`.
//!
//! [`send_wellfriend_mail`] is `sendWellfriendMail` (a fresh connection per
//! attempt, retried on transient failures); [`MailTransport`] with
//! [`send_with_transport`] is `createWellfriendMailTransport({ pooled })` with
//! `sendWellfriendMailWithTransport`, for a worker that keeps a pool.
//! Configuration is read when [`MailConfig::from_env`] is called.
//!
//! Trust: Node's bundled Mozilla roots ([`CertificateStore::WebpkiRoots`],
//! chosen explicitly so a workspace feature cannot switch it to the system
//! store) plus `NODE_EXTRA_CA_CERTS`, as Node adds them.
//!
//! Declared differences from nodemailer: one lettre timeout (the longest of
//! the socket, connection and greeting timeouts) covers each exchange where
//! nodemailer has three; MIME boundaries and the `Date` header are lettre's.
//!
//! RC2-15: this is the only Rust SMTP sender.

use std::time::Duration;

use lettre::message::header::ContentType;
use lettre::message::{Attachment as MimeAttachment, Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::PoolConfig;
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Certificate, CertificateStore, Tls, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use lettre::{Address, AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use rand::RngCore;
use serde_json::{Value, json};

pub use crate::email::{is_valid_email, normalize_email};
use crate::js;

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// `/^(1|true|yes)$/i.test(value || "")`.
fn env_bool(value: Option<String>) -> bool {
    value.is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// `envNumber(name, fallback)`: `Number(raw)` when finite and positive,
/// otherwise `fallback`.
fn env_number(value: Option<String>, fallback: f64) -> f64 {
    match value {
        None => fallback,
        Some(raw) => {
            let number = js::string_to_number(&raw);
            if number.is_finite() && number > 0.0 {
                number
            } else {
                fallback
            }
        }
    }
}

/// `getMailConfigStatus()` plus the transport options of
/// `createWellfriendMailTransport`.
#[derive(Clone)]
pub struct MailConfig {
    pub host: String,
    /// `Number(SMTP_PORT || 587)`; NaN or 0 leaves delivery unconfigured.
    pub port: f64,
    pub user: String,
    password: Option<String>,
    pub no_reply_from: String,
    pub support_from: String,
    pub contact_from: String,
    /// `SMTP_FROM_HR`: recruitment and HR mail (owner decision 2026-11-08).
    pub hr_from: String,
    /// `SMTP_HR_USER` / `SMTP_HR_PASSWORD`: the HR mailbox's own login. When
    /// both are set, mail from `hr_from` authenticates as that mailbox.
    pub hr_user: Option<String>,
    hr_password: Option<String>,
    pub secure: bool,
    pub require_tls: bool,
    pub ignore_tls: bool,
    pub ehlo_name: String,
    pub connection_timeout_ms: f64,
    pub greeting_timeout_ms: f64,
    pub socket_timeout_ms: f64,
    pub reject_unauthorized: bool,
    pub tls_servername: String,
    pub pool_connections: f64,
    pub pool_max_messages: f64,
    /// `NODE_EXTRA_CA_CERTS`: extra trusted roots, as Node adds them.
    pub extra_ca_file: Option<String>,
}

impl std::fmt::Debug for MailConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "<set>"))
            .finish_non_exhaustive()
    }
}

impl MailConfig {
    pub fn from_env() -> Self {
        let port_text = env("SMTP_PORT")
            .or_else(|| env("SUPPORT_EMAIL_PORT"))
            .unwrap_or_else(|| "587".into());
        Self {
            host: env("SMTP_HOST")
                .or_else(|| env("SUPPORT_EMAIL_HOST"))
                .unwrap_or_else(|| "mail.wellfriend.dev".into()),
            port: js::string_to_number(&port_text),
            user: env("SMTP_USER")
                .or_else(|| env("SUPPORT_EMAIL_USER"))
                .unwrap_or_else(|| "support@wellfriend.dev".into()),
            password: env("SMTP_PASSWORD")
                .or_else(|| env("SMTP_PASS"))
                .or_else(|| env("SUPPORT_EMAIL_PASSWORD")),
            no_reply_from: env("SMTP_FROM_NOREPLY")
                .or_else(|| env("SMTP_FROM_NO_REPLY"))
                .or_else(|| env("SMTP_FROM"))
                .unwrap_or_else(|| "noreply@wellfriend.dev".into()),
            support_from: env("SMTP_FROM_SUPPORT")
                .or_else(|| env("SUPPORT_EMAIL_FROM"))
                .unwrap_or_else(|| "support@wellfriend.dev".into()),
            contact_from: env("SMTP_FROM_CONTACT")
                .unwrap_or_else(|| "contact@wellfriend.dev".into()),
            hr_from: env("SMTP_FROM_HR").unwrap_or_else(|| HR_FROM.into()),
            hr_user: env("SMTP_HR_USER"),
            hr_password: env("SMTP_HR_PASSWORD"),
            secure: env_bool(env("SMTP_SECURE").or_else(|| env("SUPPORT_EMAIL_SECURE"))),
            require_tls: env_bool(
                env("SMTP_REQUIRE_TLS").or_else(|| env("SUPPORT_EMAIL_REQUIRE_TLS")),
            ),
            ignore_tls: env_bool(
                env("SMTP_IGNORE_TLS").or_else(|| env("SUPPORT_EMAIL_IGNORE_TLS")),
            ),
            ehlo_name: env("SMTP_EHLO_NAME")
                .or_else(|| env("SUPPORT_EMAIL_EHLO_NAME"))
                .unwrap_or_else(|| "wellfriend.dev".into()),
            connection_timeout_ms: env_number(env("SMTP_CONNECTION_TIMEOUT_MS"), 10_000.0),
            greeting_timeout_ms: env_number(env("SMTP_GREETING_TIMEOUT_MS"), 10_000.0),
            socket_timeout_ms: env_number(env("SMTP_SOCKET_TIMEOUT_MS"), 20_000.0),
            reject_unauthorized: !env_bool(
                env("SMTP_TLS_ALLOW_INVALID_CERT")
                    .or_else(|| env("SUPPORT_EMAIL_TLS_ALLOW_INVALID_CERT")),
            ),
            tls_servername: env("SMTP_TLS_SERVERNAME")
                .or_else(|| env("SUPPORT_EMAIL_TLS_SERVERNAME"))
                .unwrap_or_else(|| "mail.wellfriend.dev".into()),
            pool_connections: env_number(env("SMTP_POOL_CONNECTIONS"), 4.0),
            pool_max_messages: env_number(env("SMTP_POOL_MAX_MESSAGES"), 100.0),
            extra_ca_file: env("NODE_EXTRA_CA_CERTS"),
        }
    }

    /// The same transport authenticated as the HR mailbox, when its login
    /// (`SMTP_HR_USER`, `SMTP_HR_PASSWORD`) is configured.
    pub fn hr_mailbox(&self) -> Option<MailConfig> {
        let user = self.hr_user.clone().filter(|v| !v.trim().is_empty())?;
        let password = self.hr_password.clone().filter(|v| !v.is_empty())?;
        let mut config = self.clone();
        config.user = user;
        config.password = Some(password);
        Some(config)
    }

    /// Whether `from` is the HR sender address.
    pub fn is_hr_from(&self, from: &str) -> bool {
        crate::email::normalize_email(from) == resolve_sender(self, SenderIdentity::Hr).email
    }

    /// `Boolean(host && port && user && password)`.
    pub fn configured(&self) -> bool {
        !self.host.is_empty()
            && self.port.is_finite()
            && self.port != 0.0
            && !self.user.is_empty()
            && self.password.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0} contains invalid line breaks.")]
pub struct HeaderInjection(pub &'static str);

/// `rejectHeaderInjection(value, label)`.
pub fn reject_header_injection(value: &str, label: &'static str) -> Result<(), HeaderInjection> {
    let lower = value.to_ascii_lowercase();
    if value.contains('\r')
        || value.contains('\n')
        || lower.contains("%0a")
        || lower.contains("%0d")
    {
        return Err(HeaderInjection(label));
    }
    Ok(())
}

/// `sanitizeDisplayName(name)`: `(name || "").trim().slice(0, 80)`, refused
/// when it carries a line break.
pub fn sanitize_display_name(name: Option<&str>) -> Result<String, HeaderInjection> {
    let value = js::utf16_prefix(js::trim(name.unwrap_or("")), 80).to_owned();
    if !value.is_empty() {
        reject_header_injection(&value, "display name")?;
    }
    Ok(value)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingAttachment {
    pub filename: String,
    pub content: Vec<u8>,
    pub content_type: Option<String>,
}

/// `WellfriendMailInput`.
#[derive(Debug, Clone, Default)]
pub struct MailInput {
    pub to: String,
    pub subject: String,
    pub html: String,
    pub text: String,
    pub from_email: Option<String>,
    pub from_name: Option<String>,
    pub reply_to: Option<String>,
    pub attachments: Vec<OutgoingAttachment>,
}

/// `{ ok: true, messageId }` or `{ ok: false, code, message }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendResult {
    Sent { message_id: String },
    Failed { code: &'static str, message: String },
}

impl SendResult {
    fn failed(code: &'static str, message: impl Into<String>) -> Self {
        Self::Failed {
            code,
            message: message.into(),
        }
    }

    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Sent { .. })
    }
}

/// An SMTP transport (`createWellfriendMailTransport`). Building it never
/// fails: a configuration nodemailer would accept but rustls refuses (for
/// example an invalid TLS server name) surfaces as a delivery failure, like
/// a nodemailer connection error.
pub struct MailTransport {
    config: MailConfig,
    inner: Result<AsyncSmtpTransport<Tokio1Executor>, String>,
}

fn millis(value: f64) -> Duration {
    Duration::from_millis(value.clamp(1.0, 86_400_000.0) as u64)
}

impl MailTransport {
    pub fn new(config: &MailConfig, pooled: bool) -> Self {
        Self {
            config: config.clone(),
            inner: build_transport(config, pooled),
        }
    }

    pub fn config(&self) -> &MailConfig {
        &self.config
    }

    /// Connects, negotiates TLS and logs in without sending anything
    /// (nodemailer's `transporter.verify()`); `false` on any failure.
    pub async fn verify(&self) -> bool {
        match &self.inner {
            Ok(smtp) => smtp.test_connection().await.unwrap_or(false),
            Err(_) => false,
        }
    }
}

fn build_transport(
    config: &MailConfig,
    pooled: bool,
) -> Result<AsyncSmtpTransport<Tokio1Executor>, String> {
    let mut parameters = TlsParameters::builder(config.tls_servername.clone())
        .certificate_store(CertificateStore::WebpkiRoots)
        .dangerous_accept_invalid_certs(!config.reject_unauthorized);
    if let Some(file) = &config.extra_ca_file
        && let Ok(pem) = std::fs::read(file)
    {
        for block in split_pem(&pem) {
            if let Ok(certificate) = Certificate::from_pem(&block) {
                parameters = parameters.add_root_certificate(certificate);
            }
        }
    }
    let parameters = parameters
        .build_rustls()
        .map_err(|error| error.to_string())?;
    // nodemailer: `secure` wraps the connection in TLS; otherwise STARTTLS is
    // used when offered, required with `requireTLS`, skipped with `ignoreTLS`.
    let tls = if config.secure {
        Tls::Wrapper(parameters)
    } else if config.ignore_tls {
        Tls::None
    } else if config.require_tls {
        Tls::Required(parameters)
    } else {
        Tls::Opportunistic(parameters)
    };
    let port = if config.port.is_finite() && (1.0..=65535.0).contains(&config.port) {
        config.port as u16
    } else {
        587
    };
    let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&config.host)
        .port(port)
        .tls(tls)
        .hello_name(ClientId::Domain(config.ehlo_name.clone()))
        .timeout(Some(millis(
            config
                .socket_timeout_ms
                .max(config.connection_timeout_ms)
                .max(config.greeting_timeout_ms),
        )));
    if let Some(password) = &config.password {
        builder = builder.credentials(Credentials::new(config.user.clone(), password.clone()));
    }
    builder = if pooled {
        builder.pool_config(
            PoolConfig::new().max_size(config.pool_connections.clamp(1.0, 64.0) as u32),
        )
    } else {
        // One connection per transport, closed after use (`transporter.close()`).
        builder.pool_config(
            PoolConfig::new()
                .max_size(1)
                .min_idle(0)
                .idle_timeout(Duration::from_millis(1)),
        )
    };
    Ok(builder.build())
}

fn split_pem(pem: &[u8]) -> Vec<Vec<u8>> {
    let text = String::from_utf8_lossy(pem);
    let mut blocks = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        if line.starts_with("-----BEGIN CERTIFICATE-----") {
            current.clear();
        }
        current.push_str(line);
        current.push('\n');
        if line.starts_with("-----END CERTIFICATE-----") {
            blocks.push(current.clone().into_bytes());
        }
    }
    blocks
}

/// nodemailer's `_generateMessageId`: `<8-4-4-4-12 hex@envelope-from domain>`.
pub fn generate_message_id(envelope_from: &str) -> String {
    let mut bytes = [0_u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let domain = envelope_from
        .rsplit('@')
        .next()
        .filter(|d| !d.is_empty())
        .unwrap_or("localhost");
    format!(
        "<{}-{}-{}-{}-{}@{domain}>",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// nodemailer's MIME type guess for an attachment without a content type.
pub fn content_type_for(filename: &str) -> &'static str {
    let extension = filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "htm" | "html" => "text/html",
        "json" => "application/json",
        "xml" => "application/xml",
        "zip" => "application/zip",
        "ics" => "text/calendar",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}

/// `isTransientMailError(error)` for a lettre error.
fn is_transient(error: &lettre::transport::smtp::Error) -> bool {
    match error.status() {
        Some(code) => {
            let code: u16 = code.to_string().parse().unwrap_or(0);
            if [421, 450, 451, 452, 454].contains(&code) {
                return true;
            }
        }
        // Connection, socket, DNS, TLS and timeout failures (nodemailer
        // ECONNECTION, ESOCKET, ETIMEDOUT, EAI_AGAIN).
        None if !error.is_client() && !error.is_response() => return true,
        None => {}
    }
    transient_message(&error.to_string())
}

/// `/\b(421|450|451|452|454)\b|try again later|temporar|timed out|upgrading connection with starttls/i`.
pub fn transient_message(message: &str) -> bool {
    let lower = message.to_lowercase();
    if [
        "try again later",
        "temporar",
        "timed out",
        "upgrading connection with starttls",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return true;
    }
    ["421", "450", "451", "452", "454"].iter().any(|code| {
        lower.match_indices(code).any(|(index, _)| {
            let before = lower[..index].chars().next_back();
            let after = lower[index + 3..].chars().next();
            let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
            !word(before) && !word(after)
        })
    })
}

fn build_message(
    config: &MailConfig,
    input: &MailInput,
    to: &str,
    from_email: &str,
    from_name: &str,
    reply_to: Option<&str>,
) -> Result<(Message, String), String> {
    let parse = |value: &str| {
        value
            .parse::<Address>()
            .map_err(|error| format!("{value}: {error}"))
    };
    let message_id = generate_message_id(&config.user);
    let mut builder = Message::builder()
        .from(Mailbox::new(Some(from_name.to_owned()), parse(from_email)?))
        .sender(Mailbox::new(None, parse(&config.user)?))
        .to(Mailbox::new(None, parse(to)?))
        .subject(input.subject.clone())
        .message_id(Some(message_id.clone()))
        .envelope(
            lettre::address::Envelope::new(Some(parse(&config.user)?), vec![parse(to)?])
                .map_err(|error| error.to_string())?,
        );
    if let Some(reply_to) = reply_to {
        builder = builder.reply_to(Mailbox::new(None, parse(reply_to)?));
    }
    let alternative = MultiPart::alternative()
        .singlepart(
            SinglePart::builder()
                .header(ContentType::TEXT_PLAIN)
                .body(input.text.clone()),
        )
        .singlepart(
            SinglePart::builder()
                .header(ContentType::TEXT_HTML)
                .body(input.html.clone()),
        );
    let message = if input.attachments.is_empty() {
        builder.multipart(alternative)
    } else {
        let mut mixed = MultiPart::mixed().multipart(alternative);
        for attachment in &input.attachments {
            let content_type = attachment
                .content_type
                .as_deref()
                .and_then(|value| ContentType::parse(value).ok())
                .unwrap_or_else(|| {
                    ContentType::parse(content_type_for(&attachment.filename))
                        .expect("known content type")
                });
            mixed = mixed.singlepart(
                MimeAttachment::new(attachment.filename.clone())
                    .body(attachment.content.clone(), content_type),
            );
        }
        builder.multipart(mixed)
    }
    .map_err(|error| error.to_string())?;
    Ok((message, message_id))
}

/// The checks `sendWellfriendMail` and `sendWellfriendMailWithTransport` both
/// make, in their order: `Ok(Err(result))` is the result they return early.
struct Checked {
    to: String,
    from_email: String,
    from_name: String,
    reply_to: String,
}

fn check(
    config: &MailConfig,
    input: &MailInput,
) -> Result<Result<Checked, SendResult>, HeaderInjection> {
    if !config.configured() {
        return Ok(Err(SendResult::failed(
            "mail_not_configured",
            "Email delivery is not configured.",
        )));
    }
    let to = normalize_email(&input.to);
    if !is_valid_email(&to) {
        return Ok(Err(SendResult::failed(
            "invalid_recipient",
            "Recipient email is invalid.",
        )));
    }
    let from_email = normalize_email(
        input
            .from_email
            .as_deref()
            .filter(|v| !v.is_empty())
            .unwrap_or(&config.no_reply_from),
    );
    let display = sanitize_display_name(Some(
        input
            .from_name
            .as_deref()
            .filter(|v| !v.is_empty())
            .unwrap_or("Wellfriend"),
    ))?;
    let from_name = if display.is_empty() {
        "Wellfriend".to_owned()
    } else {
        display
    };
    let reply_to = input
        .reply_to
        .as_deref()
        .filter(|v| !v.is_empty())
        .map(normalize_email)
        .unwrap_or_else(|| from_email.clone());
    if !is_valid_email(&from_email) {
        return Ok(Err(SendResult::failed(
            "invalid_sender",
            "Sender email is invalid.",
        )));
    }
    if !reply_to.is_empty() && !is_valid_email(&reply_to) {
        return Ok(Err(SendResult::failed(
            "invalid_reply_to",
            "Reply-to email is invalid.",
        )));
    }
    reject_header_injection(&input.subject, "subject")?;
    reject_header_injection(&from_name, "sender name")?;
    Ok(Ok(Checked {
        to,
        from_email,
        from_name,
        reply_to,
    }))
}

/// `sendWellfriendMailWithTransport(transport, input)`. `Err` is the
/// header-injection refusal TypeScript throws (outside its `try`).
pub async fn send_with_transport(
    transport: &MailTransport,
    input: &MailInput,
) -> Result<SendResult, HeaderInjection> {
    let config = &transport.config;
    let checked = match check(config, input)? {
        Ok(checked) => checked,
        Err(result) => return Ok(result),
    };
    let smtp = match &transport.inner {
        Ok(smtp) => smtp,
        Err(message) => return Ok(SendResult::failed("delivery_failed", message.clone())),
    };
    let (message, message_id) = match build_message(
        config,
        input,
        &checked.to,
        &checked.from_email,
        &checked.from_name,
        Some(checked.reply_to.as_str()).filter(|r| !r.is_empty()),
    ) {
        Ok(built) => built,
        Err(message) => return Ok(SendResult::failed("delivery_failed", message)),
    };
    match smtp.send(message).await {
        Ok(_) => Ok(SendResult::Sent { message_id }),
        Err(error) => {
            let code = if is_transient(&error) {
                "delivery_transient"
            } else {
                "delivery_failed"
            };
            Ok(SendResult::failed(code, error.to_string()))
        }
    }
}

/// `sendWellfriendMail(input)`, with its two log events (`email_delivery_retry`,
/// `email_delivery_failed`) logged through `tracing`.
pub async fn send_wellfriend_mail(
    config: &MailConfig,
    input: &MailInput,
) -> Result<SendResult, HeaderInjection> {
    send_wellfriend_mail_logged(config, input, |event, fields| {
        tracing::warn!(event, fields = %fields);
    })
    .await
}

/// `sendWellfriendMail(input)`: a fresh connection per attempt, retried on
/// transient failures (`SMTP_SEND_ATTEMPTS`, default 3, clamped to 1..=5, a
/// fractional value bounding the loop as JavaScript's `<=` does). `log`
/// receives the two events TypeScript writes with `logger.log("warn", …)`.
pub async fn send_wellfriend_mail_logged(
    config: &MailConfig,
    input: &MailInput,
    log: impl Fn(&'static str, Value),
) -> Result<SendResult, HeaderInjection> {
    if let Err(result) = check(config, input)? {
        return Ok(result);
    }
    let attempts = env_number(env("SMTP_SEND_ATTEMPTS"), 3.0).clamp(1.0, 5.0);
    let delays = [750_u64, 2000, 5000, 9000];
    let mut attempt = 1.0;
    while attempt <= attempts {
        let transport = MailTransport::new(config, false);
        let sent = send_with_transport(&transport, input).await?;
        let (code, message) = match sent {
            SendResult::Sent { .. } => return Ok(sent),
            SendResult::Failed {
                code:
                    "recipient_rejected" | "invalid_recipient" | "invalid_sender" | "invalid_reply_to",
                ..
            } => return Ok(sent),
            SendResult::Failed { code, message } => (code, message),
        };
        let transient = code == "delivery_transient" || transient_message(&message);
        if attempt < attempts && transient {
            log(
                "email_delivery_retry",
                json!({ "attempt": js::number(attempt), "attempts": js::number(attempts), "message": message }),
            );
            let index = ((attempt - 1.0) as usize).min(delays.len() - 1);
            tokio::time::sleep(Duration::from_millis(delays[index])).await;
            attempt += 1.0;
            continue;
        }
        log("email_delivery_failed", json!({ "message": message }));
        return Ok(SendResult::failed(
            "delivery_failed",
            "Email delivery failed.",
        ));
    }
    Ok(SendResult::failed(
        "delivery_failed",
        "Email delivery failed.",
    ))
}

/// `WellfriendMailSenderIdentity` (QF-2075: here so that `wf-runtime` and
/// `wf-support`, which may not depend on it, resolve one sender).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SenderIdentity {
    NoReply,
    Support,
    Contact,
    /// `hr@wellfriend.dev`: recruitment, onboarding and HR mail.
    Hr,
}

/// The default HR sender address (owner decision 2026-11-08).
pub const HR_FROM: &str = "hr@wellfriend.dev";

/// Whether an outbox kind is HR mail, which goes from the HR sender unless
/// the row names its own sender: `recruitment_*` and `hr_*`.
pub fn is_hr_kind(kind: &str) -> bool {
    kind.starts_with("recruitment_") || kind.starts_with("hr_")
}

/// The sender address and display name an HR outbox kind defaults to.
pub fn hr_sender_for_kind(kind: &str) -> Option<(String, &'static str)> {
    is_hr_kind(kind).then(|| {
        let sender = resolve_sender(&MailConfig::from_env(), SenderIdentity::Hr);
        (sender.email, sender.name)
    })
}

/// `resolveWellfriendMailSender(identity)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sender {
    pub identity: SenderIdentity,
    pub email: String,
    pub name: &'static str,
    pub reply_to: String,
}

/// `resolveWellfriendMailSender(identity)`: the configured address when it
/// is valid, otherwise the identity's default.
pub fn resolve_sender(config: &MailConfig, identity: SenderIdentity) -> Sender {
    let (configured, fallback, name) = match identity {
        SenderIdentity::NoReply => (
            &config.no_reply_from,
            "noreply@wellfriend.dev",
            "Wellfriend",
        ),
        SenderIdentity::Support => (
            &config.support_from,
            "support@wellfriend.dev",
            "Wellfriend Support",
        ),
        SenderIdentity::Contact => (
            &config.contact_from,
            "contact@wellfriend.dev",
            "Wellfriend Contact",
        ),
        SenderIdentity::Hr => (&config.hr_from, HR_FROM, "Wellfriend HR"),
    };
    let configured = crate::email::normalize_email(configured);
    let email = if crate::email::is_valid_email(&configured) {
        configured
    } else {
        fallback.to_owned()
    };
    Sender {
        identity,
        reply_to: email.clone(),
        email,
        name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hr_mail_goes_from_the_hr_mailbox() {
        let mut config = MailConfig::from_env();
        config.hr_from = String::new();
        assert_eq!(resolve_sender(&config, SenderIdentity::Hr).email, HR_FROM);
        assert_eq!(
            resolve_sender(&config, SenderIdentity::Hr).name,
            "Wellfriend HR"
        );
        assert!(config.is_hr_from(" HR@wellfriend.dev "));
        assert!(is_hr_kind("recruitment_application_invitation"));
        assert!(is_hr_kind("hr_offer_letter"));
        assert!(!is_hr_kind("support_reply"));
        config.hr_user = None;
        assert!(config.hr_mailbox().is_none());
        config.hr_user = Some(HR_FROM.into());
        config.hr_password = Some("x".into());
        let hr = config
            .hr_mailbox()
            .expect("the HR login builds a transport config");
        assert_eq!(hr.user, HR_FROM);
    }

    #[test]
    fn header_rules_match_sanitize_ts() {
        assert_eq!(reject_header_injection("ok", "subject"), Ok(()));
        assert_eq!(
            reject_header_injection("a%0Ab", "subject"),
            Err(HeaderInjection("subject"))
        );
        assert_eq!(
            reject_header_injection("a\r\nb", "subject")
                .unwrap_err()
                .to_string(),
            "subject contains invalid line breaks."
        );
        assert_eq!(
            sanitize_display_name(Some("  Wellfriend ")).unwrap(),
            "Wellfriend"
        );
        assert!(sanitize_display_name(Some("x\ny")).is_err());
        assert_eq!(
            sanitize_display_name(Some(&"é".repeat(100)))
                .unwrap()
                .chars()
                .count(),
            80
        );
        assert_eq!(sanitize_display_name(None).unwrap(), "");
    }

    #[test]
    fn message_ids_transient_messages_and_types() {
        let id = generate_message_id("support@wellfriend.dev");
        assert!(id.starts_with('<') && id.ends_with("@wellfriend.dev>"));
        let inner = &id[1..id.find('@').unwrap()];
        assert_eq!(
            inner.split('-').map(str::len).collect::<Vec<_>>(),
            vec![8, 4, 4, 4, 12]
        );
        assert!(transient_message("451 4.3.0 Try again later"));
        assert!(transient_message("Connection timed out"));
        assert!(!transient_message("550 mailbox unavailable"));
        assert!(!transient_message("code 4210"));
        assert!(transient_message("server said 421"));
        assert_eq!(content_type_for("report.PDF"), "application/pdf");
        assert_eq!(content_type_for("x"), "application/octet-stream");
    }

    #[test]
    fn numbers_and_flags_follow_the_typescript() {
        assert!(env_bool(Some("YES".into())));
        assert!(!env_bool(Some("on".into())));
        assert_eq!(env_number(Some("2500".into()), 1.0), 2500.0);
        assert_eq!(env_number(Some("-1".into()), 7.0), 7.0);
        assert_eq!(env_number(Some("abc".into()), 7.0), 7.0);
    }

    #[test]
    fn senders_fall_back_to_their_defaults() {
        let mut config = MailConfig::from_env();
        config.contact_from = " Hello@Example.TEST ".into();
        let sender = resolve_sender(&config, SenderIdentity::Contact);
        assert_eq!(sender.email, "hello@example.test");
        assert_eq!(sender.reply_to, "hello@example.test");
        assert_eq!(sender.name, "Wellfriend Contact");
        config.support_from = "not-an-address".into();
        assert_eq!(
            resolve_sender(&config, SenderIdentity::Support).email,
            "support@wellfriend.dev"
        );
    }
}
