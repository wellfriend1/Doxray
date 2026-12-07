//! `wellfriend-envelope-key-service`: the root-controlled envelope key service.
//!
//! Environment (same names and defaults as the original Node service):
//! - `WF_KEY_SERVICE_SOCKET` (default `/run/wellfriend-envelope-key-service/service.sock`);
//! - `WF_KEY_DIRECTORY` (default `/etc/wellfriend/envelope-keys`);
//! - `WF_KEY_SERVICE_UNSAFE_TEST_MODE=true` skips the root-ownership checks,
//!   only with `WF_KEY_SERVICE_ENV=test` and never with `NODE_ENV=production`;
//! - `WF_KEY_SERVICE_ENV` (default `production`).
//!
//! `--version` prints the artifact identity the installer requires.
//! `--health-check` is a client: it sends one `health` request to the socket
//! and prints `ENVELOPE_KEY_SERVICE_HEALTHY activeRevision=<n>` (exit 0) or
//! `ENVELOPE_KEY_SERVICE_UNHEALTHY` (exit 1).

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    let arguments: Vec<String> = std::env::args().collect();
    if arguments.len() == 2 && arguments[1] == "--version" {
        println!("{}", wf_envelope_key_service::VERSION_IDENTITY);
        return std::process::ExitCode::SUCCESS;
    }
    if arguments.len() == 2 && arguments[1] == "--health-check" {
        return match wf_envelope_key_service::server::health_check(
            &wf_envelope_key_service::server::socket_from_env(),
        ) {
            Some(revision) => {
                println!("ENVELOPE_KEY_SERVICE_HEALTHY activeRevision={revision}");
                std::process::ExitCode::SUCCESS
            }
            None => {
                println!("ENVELOPE_KEY_SERVICE_UNHEALTHY");
                std::process::ExitCode::FAILURE
            }
        };
    }
    if arguments.len() > 1 {
        eprintln!("ENVELOPE_KEY_SERVICE_FAILED");
        return std::process::ExitCode::FAILURE;
    }
    match unix::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => {
            // Never a path or key material.
            eprintln!("ENVELOPE_KEY_SERVICE_FAILED");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    let arguments: Vec<String> = std::env::args().collect();
    if arguments.len() == 2 && arguments[1] == "--version" {
        println!("{}", wf_envelope_key_service::VERSION_IDENTITY);
        return std::process::ExitCode::SUCCESS;
    }
    eprintln!("ENVELOPE_KEY_SERVICE_FAILED");
    std::process::ExitCode::FAILURE
}

#[cfg(unix)]
mod unix {
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::Arc;

    use wf_envelope_key_service::server::{self, StopHandle};
    use wf_envelope_key_service::{Options, Service, ServiceError, failure};

    fn value(key: &str, fallback: &str) -> String {
        std::env::var(key)
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| fallback.to_owned())
    }

    /// Blocks SIGINT and SIGTERM in every thread and returns the set; a
    /// dedicated thread receives them with sigwait.
    fn block_shutdown_signals() -> Result<libc::sigset_t, ServiceError> {
        // SAFETY: plain libc signal-set manipulation on a zeroed set, before
        // any other thread exists.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGINT);
            libc::sigaddset(&mut set, libc::SIGTERM);
            if libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) != 0 {
                return Err(failure("SIGNAL_SETUP_FAILED"));
            }
            Ok(set)
        }
    }

    pub fn run() -> Result<(), ServiceError> {
        let environment = value("WF_KEY_SERVICE_ENV", "production");
        let unsafe_test_mode =
            std::env::var("WF_KEY_SERVICE_UNSAFE_TEST_MODE").as_deref() == Ok("true");
        if unsafe_test_mode && std::env::var("NODE_ENV").as_deref() == Ok("production") {
            return Err(failure("TEST_MODE_PROHIBITED"));
        }
        let signals = block_shutdown_signals()?;
        let service = Service::new(Options {
            key_directory: PathBuf::from(value(
                "WF_KEY_DIRECTORY",
                wf_envelope_key_service::DEFAULT_KEY_DIRECTORY,
            )),
            unsafe_test_mode,
            environment,
        })?;
        let socket = server::socket_from_env();
        let listener = server::listen(&socket, unsafe_test_mode)?;
        let stop = StopHandle::new();
        let signal_stop = stop.clone();
        std::thread::spawn(move || {
            let mut received: libc::c_int = 0;
            // SAFETY: `signals` is a valid, initialised set blocked in all threads.
            unsafe {
                libc::sigwait(&signals, &mut received);
            }
            signal_stop.stop();
        });
        {
            let mut stdout = std::io::stdout().lock();
            let _ = writeln!(stdout, "{}", wf_envelope_key_service::READY_LINE);
            let _ = stdout.flush();
        }
        server::serve(Arc::new(service), listener, &socket, &stop)
    }
}
