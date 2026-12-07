//! Node's POSIX `path.resolve`, without touching the file system.

use std::path::{Component, Path, PathBuf};

/// `path.resolve(base, ...parts)`: a relative `base` resolves against the
/// working directory, an absolute part restarts the path, empty parts are
/// skipped, and `.`/`..` resolve lexically (`..` at the root stays there).
pub fn resolve(base: impl AsRef<Path>, parts: &[&str]) -> PathBuf {
    let base = base.as_ref();
    let mut joined = if base.is_absolute() {
        base.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(base)
    };
    for part in parts {
        if part.is_empty() {
            continue;
        }
        if part.starts_with('/') {
            joined = PathBuf::from(part);
        } else {
            joined.push(part);
        }
    }
    normalize(&joined)
}

/// The lexical normalisation `path.resolve` applies, rooted at `/`.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for component in path.components() {
        match component {
            Component::RootDir | Component::Prefix(_) | Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// `statfs(path)` as Node reads it: `bavail * bsize`, the bytes an
/// unprivileged writer may still use.
pub fn available_bytes(path: &Path) -> std::io::Result<u128> {
    use std::ffi::CString;
    let c_path = CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL"))?;
    // SAFETY: `statfs` only writes into the zeroed struct it is given.
    let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::statfs(c_path.as_ptr(), &mut stats) };
    if result != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(u128::from(stats.f_bavail) * stats.f_bsize as u128)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_like_node_path_resolve() {
        assert_eq!(resolve("/a/b/../c", &[]), PathBuf::from("/a/c"));
        assert_eq!(resolve("/a/./b/", &[]), PathBuf::from("/a/b"));
        assert_eq!(resolve("/a", &["b", "", "../c"]), PathBuf::from("/a/c"));
        assert_eq!(resolve("/a", &["/x", "y"]), PathBuf::from("/x/y"));
        assert_eq!(resolve("/..", &[".."]), PathBuf::from("/"));
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(resolve("rel", &[]), normalize(&cwd.join("rel")));
    }

    #[test]
    fn reads_available_bytes() {
        assert!(available_bytes(Path::new("/")).is_ok());
        assert!(available_bytes(Path::new("/definitely/not/here")).is_err());
    }
}
