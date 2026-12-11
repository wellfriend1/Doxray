use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use crate::RunError;
use crate::store::{Result, read_optional_json};

pub(crate) fn read(variable: &str, workspace: &Path, hash: &str) -> Result<Option<Vec<u8>>> {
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
