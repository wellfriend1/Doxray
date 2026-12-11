use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use crate::RunError;
use crate::store::{Result, read_optional_json};

pub(crate) fn read(variable: &str, workspace: &Path, hash: &str) -> Result<Option<Vec<u8>>> {
    let is_digest = hash.len() == 64
        && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if is_digest {
        let local = workspace.join("passwords-v1").join(format!("{hash}.password"));
        if let Ok(meta) = std::fs::symlink_metadata(&local) {
            if meta.file_type().is_file() && meta.len() > 0 && meta.len() <= 4096 {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if meta.permissions().mode() & 0o077 != 0 {
                        return Err(RunError::Invalid("workspace password file must be private (0600)".into()));
                    }
                }
                let bytes = std::fs::read(&local)?;
                return Ok(Some(bytes));
            }
        }
    }
    if std::env::var_os(variable).is_none() {
        return Ok(None);
    }
    let scope = read_optional_json::<String>(&workspace.join("runtime-v1/scope.json"))?;
    let Some(scope) = scope else { return Ok(None) };
    read_scoped(variable, &scope, hash)
}

pub(crate) fn read_scoped(variable: &str, scope: &str, hash: &str) -> Result<Option<Vec<u8>>> {
    let Some(directory) = std::env::var_os(variable) else {
        return Ok(None);
    };
    let is_digest = |value: &str| {
        value.len() == 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    };
    if !is_digest(hash) || !is_digest(scope) {
        return Ok(None);
    }
    let path = PathBuf::from(directory)
        .join(scope)
        .join(format!("{hash}.password"));
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(RunError::Invalid(
                "configured source password file is unreadable".into(),
            ));
        }
    };
    if !metadata.file_type().is_file() {
        return Err(RunError::Invalid(
            "source password must be stored in a regular file".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(RunError::Invalid(
                "source password file must be private to its owner".into(),
            ));
        }
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|_| RunError::Invalid("configured source password file is unreadable".into()))?
        .take(4097)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err(RunError::Invalid(
            "configured source password exceeds its size limit".into(),
        ));
    }
    Ok(Some(bytes))
}

/// Fast header-based detection of password-protected PDF, ZIP, 7z, and OOXML
/// (DOCX/XLSX) files so mid-batch admission/extraction can defer ONLY the
/// encrypted occurrence with `password_required` without failing the batch.
pub fn detect_encrypted(path: &Path) -> Result<Option<&'static str>> {
    let mut head = Vec::with_capacity(65_536);
    std::fs::File::open(path)?
        .take(65_536)
        .read_to_end(&mut head)?;
    // 1) ZIP local file header general-purpose bit 0 (encrypted)
    if head.len() >= 8 && &head[0..4] == b"PK\x03\x04" && (head[6] & 0x01) != 0 {
        return Ok(Some("zip_encrypted"));
    }
    // 2) OOXML password-protected DOCX/XLSX (OLE2 compound file containing EncryptedPackage)
    if head.len() >= 8 && &head[0..8] == b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1" {
        if head.windows(16).any(|w| w == b"EncryptedPackage")
            || head.windows(32).any(|w| {
                w == b"E\0n\0c\0r\0y\0p\0t\0e\0d\0P\0a\0c\0k\0a\0g\0e"
            })
        {
            return Ok(Some("ooxml_encrypted"));
        }
    }
    // 3) PDF /Encrypt dictionary in header or trailer
    if head.starts_with(b"%PDF-") {
        if head.windows(8).any(|w| w == b"/Encrypt") {
            return Ok(Some("pdf_encrypted"));
        }
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.len() > 65_536 {
                use std::io::Seek;
                let mut f = std::fs::File::open(path)?;
                let start = meta.len().saturating_sub(32_768);
                let _ = f.seek(std::io::SeekFrom::Start(start));
                let mut tail = Vec::new();
                let _ = f.take(32_768).read_to_end(&mut tail);
                if tail.windows(8).any(|w| w == b"/Encrypt") {
                    return Ok(Some("pdf_encrypted"));
                }
            }
        }
    }
    Ok(None)
}

/// Store a user-supplied password for a deferred `password_required` occurrence
/// in a private owner-only file under the workspace password vault.
pub fn store_unlock(workspace: &crate::Workspace, occurrence: u64, password: &str) -> Result<serde_json::Value> {
    if password.is_empty() || password.len() > 4096 {
        return Err(RunError::Invalid("password must be 1..=4096 bytes".into()));
    }
    let (admitted, path) = workspace.open_source(occurrence)?;
    let source = admitted
        .source
        .ok_or_else(|| RunError::Invalid("occurrence has no admitted source".into()))?;
    let vault = workspace.root().join("passwords-v1");
    std::fs::create_dir_all(&vault)?;
    let key_file = vault.join(format!("{}.password", source.sha256));
    std::fs::write(&key_file, password.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&vault, std::fs::Permissions::from_mode(0o700))?;
        std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600))?;
    }
    let enc_kind = detect_encrypted(&path)?;
    Ok(serde_json::json!({
        "occurrence": occurrence,
        "source_sha256": source.sha256,
        "encryption_kind": enc_kind,
        "unlock_stored": true,
        "ready_for_retry": true,
    }))
}
