//! Envelope encryption (`wf_foundation::envelope`) for the two secrets OCR
//! must read back: webhook signing secrets and a file password on its way to
//! intake. The key context is derived from the owner and the subject, so a
//! sealed value only opens for the row it belongs to.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};
use wf_foundation::envelope::{
    ActorType, EnvelopeEncryptionMetadata, EnvelopeKeyService, StorageOperationContext,
    decrypt_object_bytes, encrypt_object_bytes,
};

use crate::error::{ApiCode, ApiResult, OcrApiError};

/// The key context of one sealed value.
pub fn context(purpose: &str, user_id: &str, subject: &str) -> StorageOperationContext {
    let id = format!("ocr-{purpose}:{subject}");
    StorageOperationContext {
        request_id: id.clone(),
        trace_id: id.clone(),
        span_id: id,
        organisation_id: "ocr".to_owned(),
        workspace_id: user_id.to_owned(),
        actor_type: ActorType::User,
        actor_id: user_id.to_owned(),
        policy_decision_id: None,
        tool_job_id: None,
        dispatch_id: None,
        attempt_id: None,
        document_id: None,
        version_id: None,
        backend_id: None,
        extra: Map::new(),
    }
}

/// A sealed secret as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sealed {
    pub ciphertext: Vec<u8>,
    pub encryption: Value,
    pub wrapped_key: String,
    pub sha256: String,
}

impl Sealed {
    /// The JSON form kept in a task payload.
    pub fn to_json(&self) -> Value {
        json!({
            "ciphertext": STANDARD.encode(&self.ciphertext),
            "encryption": self.encryption,
            "wrappedKey": self.wrapped_key,
            "sha256": self.sha256,
        })
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        Some(Sealed {
            ciphertext: STANDARD.decode(value.get("ciphertext")?.as_str()?).ok()?,
            encryption: value.get("encryption")?.clone(),
            wrapped_key: value.get("wrappedKey")?.as_str()?.to_owned(),
            sha256: value.get("sha256")?.as_str()?.to_owned(),
        })
    }
}

fn unavailable() -> OcrApiError {
    OcrApiError::new(ApiCode::EngineBusy)
        .message("Secure storage is unavailable right now; retry later.")
}

pub async fn seal(
    service: Option<&dyn EnvelopeKeyService>,
    context: &StorageOperationContext,
    plaintext: &[u8],
) -> ApiResult<Sealed> {
    let service = service.ok_or_else(|| unavailable().detail("no envelope key service"))?;
    let encrypted = encrypt_object_bytes(plaintext, true, context, Some(service))
        .await
        .map_err(|error| unavailable().detail(error))?;
    let (Some(metadata), Some(wrapped)) = (encrypted.metadata, encrypted.wrapped_key_base64) else {
        return Err(unavailable().detail("the envelope returned no key"));
    };
    Ok(Sealed {
        ciphertext: encrypted.stored_bytes,
        encryption: serde_json::to_value(&metadata).map_err(OcrApiError::internal)?,
        wrapped_key: wrapped,
        sha256: encrypted.plaintext_sha256,
    })
}

pub async fn open(
    service: Option<&dyn EnvelopeKeyService>,
    context: &StorageOperationContext,
    sealed: &Sealed,
) -> ApiResult<Vec<u8>> {
    let service = service.ok_or_else(|| unavailable().detail("no envelope key service"))?;
    let metadata = EnvelopeEncryptionMetadata::from_stored(&sealed.encryption);
    decrypt_object_bytes(
        &sealed.ciphertext,
        &sealed.sha256,
        metadata.as_ref(),
        Some(&sealed.wrapped_key),
        context,
        Some(service),
    )
    .await
    .map_err(|error| unavailable().detail(error))
}
