//! Root-key custody checks.
//!
//! In production the key directory and every file read from it must be a real
//! directory or regular file (never a symlink), owned by root, with no group
//! or other permission bits, and the service itself must run as root. Unsafe
//! test mode (only with `WF_KEY_SERVICE_ENV=test`) keeps the type and symlink
//! checks and skips the ownership ones.

use std::fs;
use std::io::Read;
use std::path::Path;

use zeroize::Zeroizing;

/// Largest custody file read (the files hold a revision number or one base64
/// key); a larger file is refused.
pub const MAX_CUSTODY_FILE_BYTES: usize = 2048;

#[derive(Debug, PartialEq, Eq)]
pub enum CustodyError {
    /// Wrong type, symlink, ownership or mode.
    Invalid,
    /// The file could not be opened or read, or is too large.
    Unreadable,
}

/// Checks the custody of `target` (a directory when `directory`).
pub fn check(target: &Path, directory: bool, unsafe_test_mode: bool) -> Result<(), CustodyError> {
    if cfg!(not(unix)) && !unsafe_test_mode {
        // Production custody requires root on Linux.
        return Err(CustodyError::Invalid);
    }
    let metadata = fs::symlink_metadata(target).map_err(|_| CustodyError::Invalid)?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() || file_type.is_dir() != directory {
        return Err(CustodyError::Invalid);
    }
    if !directory && !file_type.is_file() {
        return Err(CustodyError::Invalid);
    }
    if !unsafe_test_mode && !root_only(&metadata) {
        return Err(CustodyError::Invalid);
    }
    Ok(())
}

#[cfg(unix)]
fn root_only(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    running_as_root() && metadata.uid() == 0 && metadata.mode() & 0o077 == 0
}

#[cfg(not(unix))]
fn root_only(_metadata: &fs::Metadata) -> bool {
    false
}

/// Whether the effective user is root.
#[cfg(unix)]
pub fn running_as_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// Reads `directory/name` after checking the custody of both, refusing to
/// follow a symlink swapped in between the check and the open.
pub fn read_file(
    directory: &Path,
    name: &str,
    unsafe_test_mode: bool,
) -> Result<Zeroizing<Vec<u8>>, CustodyError> {
    check(directory, true, unsafe_test_mode)?;
    let target = directory.join(name);
    check(&target, false, unsafe_test_mode)?;
    let file = open_no_follow(&target).map_err(|_| CustodyError::Unreadable)?;
    let mut raw = Zeroizing::new(Vec::with_capacity(MAX_CUSTODY_FILE_BYTES + 1));
    file.take(MAX_CUSTODY_FILE_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| CustodyError::Unreadable)?;
    if raw.len() > MAX_CUSTODY_FILE_BYTES {
        return Err(CustodyError::Unreadable);
    }
    Ok(raw)
}

#[cfg(unix)]
fn open_no_follow(target: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(target)
}

#[cfg(not(unix))]
fn open_no_follow(target: &Path) -> std::io::Result<fs::File> {
    fs::File::open(target)
}
