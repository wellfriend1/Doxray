//! A host-authenticated delivery boundary. Mail headers never confer authority.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::contracts::{MailProvenance, Receipt, SourceFormat, SourceRole, SourceVersion, digest};
use crate::store::Result;
use crate::{RunError, Workspace};

/// Gateway verifies the actual sending mailbox before forwarding; the
/// signed assertion binds that mailbox to the message, recipient and run.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Assertion {
    pub gateway: String,
    pub delivery: String,
    pub scope: String,
    pub sender: String,
    pub recipient: String,
    pub sha256: String,
    pub expires_unix: u64,
}

pub struct Policy<'a> {
    pub gateway: &'a str,
    pub recipient: &'a str,
    pub allowed_senders: &'a [&'a str],
    /// At least 32 random bytes held by the authorized host and gateway.
    pub secret: &'a [u8],
}

pub(crate) struct VerifiedMail {
    hash: String,
    pub provenance: MailProvenance,
}

impl VerifiedMail {
    pub(crate) fn verify_bytes(&mut self, source: &SourceVersion, path: &Path) -> Result<()> {
        if source.format != SourceFormat::Eml
            || source.sha256 != self.hash
            || source.bytes > 4 << 20
        {
            return Err(RunError::Conflict(
                "signed mail does not match the bounded EML snapshot".into(),
            ));
        }
        // Match the gateway-authenticated author against a restricted RFC
        // 5322 profile. Header-only claims cannot grant an allowlist match.
        self.verify_headers(&std::fs::read(path)?)
    }

    fn verify_headers(&mut self, bytes: &[u8]) -> Result<()> {
        let actual = ocr_intake::eml::parse_part(bytes, 0);
        let mut from = actual
            .headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case("from"));
        let author = from.next().and_then(|(_, address)| author_mailbox(address));
        if from.next().is_some() || author.as_deref() != Some(self.provenance.sender.as_str()) {
            return Err(RunError::Conflict(
                "EML From differs from the authenticated mailbox or is ambiguous".into(),
            ));
        }
        let mut identifiers = actual
            .headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case("message-id"));
        self.provenance.message_id = identifiers.next().and_then(|(_, value)| {
            let value = value.trim();
            let identifier = value.strip_prefix('<')?.strip_suffix('>')?;
            (identifiers.next().is_none()
                && identifier.contains('@')
                && identifier.len() <= 254
                && identifier
                    .bytes()
                    .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'<' | b'>')))
            .then(|| value.to_owned())
        });
        Ok(())
    }
}

/// Bytes to sign with HMAC-SHA256 (`Assertion` fields in the declared order).
pub fn signing_bytes(assertion: &Assertion) -> Result<Vec<u8>> {
    let mut bytes = b"doxray-authenticated-mail-v1\0".to_vec();
    bytes.extend(serde_json::to_vec(assertion)?);
    Ok(bytes)
}

/// A gateway closes this draft only after reconciling its trusted delivery IDs.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Cutoff {
    pub gateway: String,
    pub scope: String,
    pub key: String,
    pub deliveries: Vec<String>,
    pub expires_unix: u64,
}

pub fn cutoff_signing_bytes(cutoff: &Cutoff) -> Result<Vec<u8>> {
    let mut bytes = b"doxray-authenticated-mail-cutoff-v1\0".to_vec();
    bytes.extend(serde_json::to_vec(cutoff)?);
    Ok(bytes)
}

pub fn queue(
    workspace: &Workspace,
    cutoff: &Cutoff,
    signature: &[u8],
    policy: &Policy<'_>,
) -> Result<crate::runtime::RunStatus> {
    use crate::contracts::Workflow;
    use crate::runtime::Runtime;
    use crate::store::check_key;

    check_key(&cutoff.key)?;
    if cutoff.gateway != policy.gateway || !(1..=256).contains(&cutoff.deliveries.len()) {
        return Err(unauthorized());
    }
    check_signature(&cutoff_signing_bytes(cutoff)?, signature, policy.secret)?;
    let runtime = Runtime::open(workspace)?;
    check_fresh(&runtime.scope()?, &cutoff.scope, cutoff.expires_unix, 600)?;
    for delivery in &cutoff.deliveries {
        check_key(delivery)?;
    }
    let expected: BTreeSet<_> = cutoff.deliveries.iter().map(String::as_str).collect();
    if expected.len() != cutoff.deliveries.len() {
        return Err(RunError::Invalid(
            "duplicate delivery in the mail cutoff".into(),
        ));
    }
    let recipient = mailbox(policy.recipient).ok_or_else(unauthorized)?;
    let key = format!(
        "mail-{}",
        digest(serde_json::to_vec(&(&cutoff.gateway, &cutoff.key))?)
    );
    workspace.seal_if(Some(Workflow::DocumentAnalysis), Some(&key), |receipts| {
        let actual = receipts
            .iter()
            .filter(|receipt| receipt.parent.is_none())
            .map(|receipt| {
                let mail = receipt
                    .mail
                    .as_ref()
                    .filter(|mail| mail.gateway == cutoff.gateway && mail.recipient == recipient)
                    .ok_or_else(|| {
                        RunError::Conflict(
                            "draft contains a delivery outside the signed mail route".into(),
                        )
                    })?;
                Ok(mail.delivery.as_str())
            })
            .collect::<Result<BTreeSet<_>>>()?;
        if actual != expected {
            return Err(RunError::Conflict(
                "signed mail cutoff does not match admitted deliveries".into(),
            ));
        }
        Ok(())
    })?;
    runtime.start(&key)
}

#[cfg(feature = "http")]
pub(crate) fn resume_trigger(workspace: &Workspace, work_locally: bool) -> Result<()> {
    use crate::runtime::{Phase, Runtime};
    if let Some(key) = trigger_key(workspace)? {
        let runtime = Runtime::open(workspace)?;
        let status = runtime.start(&key)?;
        if work_locally && matches!(status.phase, Phase::Queued | Phase::Running) {
            runtime.work()?;
        }
    }
    Ok(())
}

#[cfg(feature = "http")]
pub(crate) fn trigger_key(workspace: &Workspace) -> Result<Option<String>> {
    workspace.check_erased()?;
    if let Some(key) = workspace.manifest()?.and_then(|manifest| manifest.mail_trigger) {
        return Ok(Some(key));
    }
    crate::store::read_optional_json(&workspace.root().join("mail-trigger.json"))
}

pub fn admit(
    workspace: &Workspace,
    path: &Path,
    assertion: &Assertion,
    signature: &[u8],
    policy: &Policy<'_>,
) -> Result<Receipt> {
    admit_with_attachment_policy(workspace, path, assertion, signature, policy, false)
}

pub(crate) fn admit_with_attachment_policy(
    workspace: &Workspace,
    path: &Path,
    assertion: &Assertion,
    signature: &[u8],
    policy: &Policy<'_>,
    pdf_attachments_only: bool,
) -> Result<Receipt> {
    let scope = crate::runtime::Runtime::open(workspace)?.scope()?;
    let (key, mut mail) =
        validate_delivery(&scope, assertion, signature, policy, signing_bytes, 600)?;
    mail.provenance.pdf_attachments_only = pdf_attachments_only;
    workspace.admit_checked(&key, SourceRole::Document, path, Some(mail))
}

#[cfg(feature = "mailbox")]
pub fn mailbox_signing_bytes(assertion: &Assertion) -> Result<Vec<u8>> {
    let mut bytes = b"doxray-authenticated-mailbox-v1\0".to_vec();
    bytes.extend(serde_json::to_vec(assertion)?);
    Ok(bytes)
}

#[cfg(feature = "mailbox")]
pub(crate) fn admit_mailbox(
    workspace: &Workspace,
    bytes: &[u8],
    assertion: &Assertion,
    signature: &[u8],
    policy: &Policy<'_>,
    pdf_attachments_only: bool,
) -> Result<Option<Receipt>> {
    use std::io::Write;

    let scope = crate::runtime::Runtime::open(workspace)?.scope()?;
    let (key, mut mail) = match validate_delivery(
        &scope,
        assertion,
        signature,
        policy,
        mailbox_signing_bytes,
        30 * 86_400,
    ) {
        Ok(verified) => verified,
        Err(RunError::Conflict(_) | RunError::Invalid(_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    if digest(bytes) != assertion.sha256 || mail.verify_headers(bytes).is_err() {
        return Ok(None);
    }
    mail.provenance.pdf_attachments_only = pdf_attachments_only;
    let temporary = tempfile::tempdir_in(workspace.root().join("mail-sync"))?;
    let path = temporary.path().join("delivery.eml");
    std::fs::File::create(&path)?.write_all(bytes)?;
    workspace
        .admit_checked(&key, SourceRole::Document, &path, Some(mail))
        .map(Some)
}

fn validate_delivery(
    scope: &str,
    assertion: &Assertion,
    signature: &[u8],
    policy: &Policy<'_>,
    payload: impl FnOnce(&Assertion) -> Result<Vec<u8>>,
    max_lifetime: u64,
) -> Result<(String, VerifiedMail)> {
    crate::store::check_key(&assertion.delivery)?;
    crate::store::check_key(&assertion.gateway)?;
    if assertion.scope.len() != 64
        || assertion.gateway != policy.gateway
        || assertion.recipient.len() > 254
        || assertion.sender.len() > 254
        || assertion.sha256.len() != 64
        || !assertion
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(unauthorized());
    }
    check_signature(&payload(assertion)?, signature, policy.secret)?;
    check_fresh(
        scope,
        &assertion.scope,
        assertion.expires_unix,
        max_lifetime,
    )?;
    let sender = mailbox(&assertion.sender).ok_or_else(unauthorized)?;
    let recipient = mailbox(&assertion.recipient).ok_or_else(unauthorized)?;
    if mailbox(policy.recipient).as_deref() != Some(recipient.as_str())
        || !policy
            .allowed_senders
            .iter()
            .any(|allowed| allowed_sender(allowed, &sender))
    {
        return Err(unauthorized());
    }
    let key = digest(serde_json::to_vec(&(
        "mail-delivery-v1",
        &assertion.gateway,
        &assertion.delivery,
    ))?);
    Ok((
        key,
        VerifiedMail {
            hash: assertion.sha256.clone(),
            provenance: MailProvenance {
                gateway: assertion.gateway.clone(),
                delivery: assertion.delivery.clone(),
                sender,
                recipient,
                message_id: None,
                pdf_attachments_only: false,
            },
        },
    ))
}

/// Accept a single bare mailbox or name-addr. Display text never supplies
/// authority; group syntax and multiple visible authors remain invalid.
fn author_mailbox(value: &str) -> Option<String> {
    let value = value.trim();
    if value.len() > 4096 || value.chars().any(|ch| ch.is_control() && ch != '\t') {
        return None;
    }
    if let Some(address) = mailbox(value) {
        return Some(address);
    }
    let (display, address) = value.strip_suffix('>')?.rsplit_once('<')?;
    let display = display.trim();
    if let Some(quoted) = display.strip_prefix('"').and_then(|text| text.strip_suffix('"')) {
        let mut escaped = false;
        for ch in quoted.chars() {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                return None;
            }
        }
        if escaped {
            return None;
        }
    } else if display
        .chars()
        .any(|ch| matches!(ch, '<' | '>' | ',' | ':' | ';' | '@' | '"' | '\\' | '(' | ')'))
    {
        return None;
    }
    mailbox(address.trim())
}

pub(crate) fn mailbox(address: &str) -> Option<String> {
    let (name, domain) = address.split_once('@')?;
    if name.is_empty()
        || name.len() > 64
        || name.starts_with('.')
        || name.ends_with('.')
        || name.contains("..")
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&byte))
    {
        return None;
    }
    Some(format!("{name}@{}", normalize_domain(domain)?))
}

fn normalize_domain(value: &str) -> Option<String> {
    let domain = idna::domain_to_ascii_strict(value)
        .ok()?
        .to_ascii_lowercase();
    (domain.contains('.')
        && domain.len() <= 253
        && !domain.ends_with('.')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        }))
    .then_some(domain)
}

fn allowed_sender(rule: &str, sender: &str) -> bool {
    let Some(domain) = rule.strip_prefix('@') else {
        return mailbox(rule).as_deref() == Some(sender);
    };
    let Some((_, actual)) = sender.rsplit_once('@') else {
        return false;
    };
    if let Some(subdomains) = domain.strip_prefix("*.") {
        return normalize_domain(subdomains).is_some_and(|domain| {
            actual
                .strip_suffix(domain.as_str())
                .is_some_and(|prefix| prefix.ends_with('.'))
        });
    }
    normalize_domain(domain).as_deref() == Some(actual)
}

fn unauthorized() -> RunError {
    RunError::Conflict("mail assertion is stale, invalid, or outside the gateway policy".into())
}

fn check_signature(bytes: &[u8], signature: &[u8], secret: &[u8]) -> Result<()> {
    if !(32..=1024).contains(&secret.len()) || signature.len() != 32 {
        return Err(unauthorized());
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).map_err(|_| unauthorized())?;
    mac.update(bytes);
    mac.verify_slice(signature).map_err(|_| unauthorized())
}

fn check_fresh(
    expected_scope: &str,
    scope: &str,
    expiration: u64,
    max_lifetime: u64,
) -> Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| unauthorized())?
        .as_secs();
    if expiration < now || expiration - now > max_lifetime || scope != expected_scope {
        return Err(unauthorized());
    }
    Ok(())
}
