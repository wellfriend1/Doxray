//! QF-3601: the directories the production core must be able to write, checked
//! before it serves. The core runs with `ProtectSystem=strict`; its unit
//! reaches these directories through optional `ReadWritePaths=-<dir>` entries,
//! which systemd silently skips when a directory is missing at start. The core
//! then saw a read-only checkout and every upload failed with "Read-only file
//! system" (2026-11-13). A missing or unwritable directory now stops the core
//! at start (exit 2, a configuration refusal) with the path named, so the
//! installer's health gate rolls the release back instead of serving.

use std::path::{Path, PathBuf};

/// One required writable directory: what it is for and where it resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WritableDir {
    pub purpose: &'static str,
    pub path: PathBuf,
}

fn resolve(
    cwd: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    name: &str,
    fallback: &[&str],
) -> PathBuf {
    match env(name).filter(|value| !value.trim().is_empty()) {
        Some(value) => cwd.join(value.trim()),
        None => fallback
            .iter()
            .fold(cwd.to_path_buf(), |path, part| path.join(part)),
    }
}

/// The core's writable directories, resolved like the handlers resolve them:
/// the upload sessions and staged uploads (`wf_documents::uploads::shared`),
/// the customer-failure spool (`wf_public::intake`, always `<cwd>/var/...`)
/// and the private recruitment store.
pub fn core_writable_dirs(cwd: &Path, env: &dyn Fn(&str) -> Option<String>) -> Vec<WritableDir> {
    vec![
        WritableDir {
            purpose: "upload sessions",
            path: resolve(
                cwd,
                env,
                "WELLFRIEND_UPLOAD_STORAGE_ROOT",
                &["var", "tool-upload-sessions"],
            ),
        },
        WritableDir {
            purpose: "staged uploads",
            path: resolve(
                cwd,
                env,
                "WELLFRIEND_STAGING_STORAGE_ROOT",
                &["var", "tool-staging"],
            ),
        },
        WritableDir {
            purpose: "customer-failure spool",
            path: cwd.join("var").join("customer-failures"),
        },
        WritableDir {
            purpose: "recruitment store",
            path: resolve(
                cwd,
                env,
                "WELLFRIEND_RECRUITMENT_STORAGE_ROOT",
                &[".wellfriend-private", "recruitment"],
            ),
        },
    ]
}

/// Proves each directory exists and accepts a new file (created, then
/// removed). The error names every directory that fails and why.
pub fn check(dirs: &[WritableDir]) -> Result<(), String> {
    let mut problems = Vec::new();
    for dir in dirs {
        if !dir.path.is_dir() {
            problems.push(format!(
                "{} directory {} is missing (scripts/install-core-rs.sh --ensure-writable-dirs creates it)",
                dir.purpose,
                dir.path.display()
            ));
            continue;
        }
        let probe = dir.path.join(format!(
            ".wellfriend-core-write-probe-{}",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(_) => {
                let _ = std::fs::remove_file(&probe);
            }
            Err(error) => problems.push(format!(
                "{} directory {} is not writable: {error}",
                dir.purpose,
                dir.path.display()
            )),
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "CORE_RS_WRITABLE_DIR_UNAVAILABLE {}",
            problems.join("; ")
        ))
    }
}

/// The production check: the process's working directory and environment.
pub fn check_core_writable_dirs() -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|error| {
        format!("CORE_RS_WRITABLE_DIR_UNAVAILABLE no working directory: {error}")
    })?;
    check(&core_writable_dirs(&cwd, &|name| std::env::var(name).ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_or_unwritable_directory_is_refused_and_named() {
        let base = std::env::temp_dir().join(format!("wf-core-writable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let no_env = |_: &str| None;
        let dirs = core_writable_dirs(&base, &no_env);
        assert_eq!(
            dirs.iter()
                .map(|d| d.path.strip_prefix(&base).unwrap().to_path_buf())
                .collect::<Vec<_>>(),
            [
                PathBuf::from("var/tool-upload-sessions"),
                PathBuf::from("var/tool-staging"),
                PathBuf::from("var/customer-failures"),
                PathBuf::from(".wellfriend-private/recruitment"),
            ]
        );
        // Nothing exists yet: every directory is named, and none is created.
        let error = check(&dirs).expect_err("missing directories are refused");
        assert!(
            error.starts_with("CORE_RS_WRITABLE_DIR_UNAVAILABLE"),
            "{error}"
        );
        assert!(error.contains("var/tool-staging is missing"), "{error}");
        assert!(
            error.contains("var/customer-failures is missing"),
            "{error}"
        );
        assert!(
            !base.join("var/tool-staging").exists(),
            "the check never creates a directory"
        );
        for dir in &dirs {
            std::fs::create_dir_all(&dir.path).unwrap();
        }
        check(&dirs).expect("every directory exists and is writable");
        // An environment override resolves against the working directory.
        let env = |name: &str| {
            (name == "WELLFRIEND_STAGING_STORAGE_ROOT").then(|| "elsewhere/staging".to_owned())
        };
        assert_eq!(
            core_writable_dirs(&base, &env)[1].path,
            base.join("elsewhere/staging")
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
