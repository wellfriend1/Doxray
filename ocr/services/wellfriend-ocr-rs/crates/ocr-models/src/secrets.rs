//! Key files, with the tools worker's checks
//! (`services/wellfriend-execution-rs/tools-worker/src/ai/provider.rs`):
//! the path is absolute and normalised, is not a symlink, is a regular file
//! with no group or other permission bits (0600 / 0400), and the trimmed
//! contents pass a per-provider format check. Keys never appear in `Debug`.

use std::fmt;
use std::path::Path;

use crate::error::{ModelError, ModelErrorKind};

/// A secret string. `Debug` and `Display` are redacted.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Secret(value.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// Format rules for a key's contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyFormat {
    pub prefix: Option<String>,
    pub min_len: usize,
    pub max_len: usize,
}

impl KeyFormat {
    /// Anthropic API keys: `sk-ant-` prefix, 24 to 512 characters.
    pub fn anthropic() -> Self {
        KeyFormat {
            prefix: Some("sk-ant-".into()),
            min_len: 24,
            max_len: 512,
        }
    }
    /// Any bearer-style key: 8 to 4096 characters, no whitespace.
    pub fn opaque() -> Self {
        KeyFormat {
            prefix: None,
            min_len: 8,
            max_len: 4096,
        }
    }
    /// A JSON credential document (Bedrock): up to 8 KiB, whitespace allowed.
    pub fn json_document() -> Self {
        KeyFormat {
            prefix: None,
            min_len: 2,
            max_len: 8192,
        }
    }

    pub fn validate(&self, value: &str, allow_whitespace: bool) -> Result<(), ModelError> {
        let len = value.chars().count();
        let prefix_ok = self.prefix.as_deref().is_none_or(|p| value.starts_with(p));
        if !prefix_ok
            || !(self.min_len..=self.max_len).contains(&len)
            || (!allow_whitespace && value.chars().any(char::is_whitespace))
        {
            return Err(ModelError::new(
                ModelErrorKind::Auth,
                "The provider credential format is invalid.",
            ));
        }
        Ok(())
    }
}

/// `os.path.abspath(path) == path`: absolute and already normalised.
pub fn normalized_absolute(raw: &str) -> bool {
    raw.starts_with('/')
        && (raw == "/"
            || (!raw.ends_with('/')
                && raw[1..]
                    .split('/')
                    .all(|part| !part.is_empty() && part != "." && part != "..")))
}

fn auth(detail: &str) -> ModelError {
    ModelError::new(ModelErrorKind::Auth, detail)
}

/// Reads a private secret file and returns its trimmed contents.
pub fn read_secret_file(raw: &str, max_bytes: usize) -> Result<String, ModelError> {
    let path = Path::new(raw);
    let metadata = std::fs::symlink_metadata(path);
    if !normalized_absolute(raw) || metadata.as_ref().is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(auth("The provider key file path is not approved."));
    }
    let metadata = metadata.map_err(|_| auth("The provider key file is unavailable."))?;
    #[cfg(unix)]
    let private = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o077 == 0
    };
    #[cfg(not(unix))]
    let private = true;
    if !metadata.is_file() || !private {
        return Err(auth("The provider key file permissions are not private."));
    }
    if metadata.len() > max_bytes as u64 {
        return Err(auth("The provider key file is too large."));
    }
    let bytes = std::fs::read(path).map_err(|_| auth("The provider key file is unavailable."))?;
    let text =
        String::from_utf8(bytes).map_err(|_| auth("The provider key file is unavailable."))?;
    Ok(text.trim().to_owned())
}

/// Reads and checks a single-token key (no whitespace inside).
pub fn read_key_file(raw: &str, format: &KeyFormat) -> Result<Secret, ModelError> {
    let value = read_secret_file(raw, format.max_len + 64)?;
    format.validate(&value, false)?;
    Ok(Secret(value))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ocr-models-secrets-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn rand_suffix() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }

    #[test]
    fn key_file_checks_match_the_tools_worker() {
        let dir = temp_dir();
        let good = dir.join("good.key");
        std::fs::write(&good, "sk-ant-api03-abcdefghijklmnopqrstuvwxyz\n").unwrap();
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o600)).unwrap();
        let key = read_key_file(good.to_str().unwrap(), &KeyFormat::anthropic()).unwrap();
        assert_eq!(key.expose(), "sk-ant-api03-abcdefghijklmnopqrstuvwxyz");
        assert_eq!(format!("{key:?}"), "Secret(<redacted>)");

        // Group-readable is refused.
        let open = dir.join("open.key");
        std::fs::write(&open, "sk-ant-api03-abcdefghijklmnopqrstuvwxyz").unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert_eq!(
            read_key_file(open.to_str().unwrap(), &KeyFormat::anthropic())
                .unwrap_err()
                .kind,
            ModelErrorKind::Auth
        );

        // A symlink is refused even when its target is private.
        let link = dir.join("link.key");
        std::os::unix::fs::symlink(&good, &link).unwrap();
        assert!(read_key_file(link.to_str().unwrap(), &KeyFormat::anthropic()).is_err());

        // Wrong prefix, relative or unnormalised paths are refused.
        let wrong = dir.join("wrong.key");
        std::fs::write(&wrong, "sk-proj-abcdefghijklmnopqrstuvwxyz").unwrap();
        std::fs::set_permissions(&wrong, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(read_key_file(wrong.to_str().unwrap(), &KeyFormat::anthropic()).is_err());
        assert!(read_key_file(wrong.to_str().unwrap(), &KeyFormat::opaque()).is_ok());
        assert!(read_key_file("relative.key", &KeyFormat::opaque()).is_err());
        let unnormalised = format!(
            "{}/../{}/good.key",
            dir.display(),
            dir.file_name().unwrap().to_str().unwrap()
        );
        assert!(read_key_file(&unnormalised, &KeyFormat::anthropic()).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
