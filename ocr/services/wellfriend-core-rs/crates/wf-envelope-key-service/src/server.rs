//! The Unix-socket server: one request frame and one response per connection.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use crate::service::{MAX_REQUEST_BYTES, Service, ServiceError, failure, invalid_request};

/// Whole-connection deadline (read and write).
pub const CONNECTION_DEADLINE: Duration = Duration::from_secs(5);
/// Connections beyond this many are closed at once.
pub const MAX_CONNECTIONS: usize = 128;

/// Binds the socket after checking its path: absolute, inside a real
/// directory, never replacing a non-socket file or a socket another service
/// still answers on, and (outside test mode) never removing a stale socket
/// that others could reach. The socket is left at mode 0660 (the unit's
/// group is the clients' group).
pub fn listen(socket_path: &Path, unsafe_test_mode: bool) -> Result<UnixListener, ServiceError> {
    if !socket_path.is_absolute() {
        return Err(failure("SOCKET_PATH_INVALID"));
    }
    let parent = socket_path.parent().ok_or(failure("SOCKET_PATH_INVALID"))?;
    let parent_type = std::fs::symlink_metadata(parent)
        .map_err(|_| failure("SOCKET_PATH_INVALID"))?
        .file_type();
    if !parent_type.is_dir() || parent_type.is_symlink() {
        return Err(failure("SOCKET_PATH_INVALID"));
    }
    match std::fs::symlink_metadata(socket_path) {
        Ok(existing) => {
            if !existing.file_type().is_socket() {
                return Err(failure("SOCKET_PATH_OCCUPIED"));
            }
            if UnixStream::connect(socket_path).is_ok() {
                return Err(failure("SOCKET_ALREADY_ACTIVE"));
            }
            if !unsafe_test_mode && existing.permissions().mode() & 0o007 != 0 {
                return Err(failure("SOCKET_CUSTODY_INVALID"));
            }
            std::fs::remove_file(socket_path).map_err(|_| failure("SOCKET_PATH_OCCUPIED"))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(failure("SOCKET_PATH_INVALID")),
    }
    let listener = UnixListener::bind(socket_path).map_err(|_| failure("SOCKET_LISTEN_FAILED"))?;
    if std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o660)).is_err() {
        drop(listener);
        let _ = std::fs::remove_file(socket_path);
        return Err(failure("SOCKET_CUSTODY_INVALID"));
    }
    Ok(listener)
}

#[derive(Default)]
struct Shared {
    stopping: AtomicBool,
    /// The listening descriptor while `serve` owns it.
    listener: Mutex<Option<i32>>,
    active: Mutex<HashMap<u64, UnixStream>>,
    in_flight: AtomicUsize,
    next: AtomicU64,
}

/// Stops a running [`serve`]: no new connections, open ones are closed.
#[derive(Clone, Default)]
pub struct StopHandle(Arc<Shared>);

impl StopHandle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stop(&self) {
        self.0.stopping.store(true, Ordering::SeqCst);
        if let Some(fd) = *self.0.listener.lock().unwrap_or_else(|e| e.into_inner()) {
            // SAFETY: the descriptor stays open while it is registered here
            // (serve clears it under this lock before closing the listener).
            // On Linux, shutting a listening socket down wakes a blocked accept.
            unsafe {
                libc::shutdown(fd, libc::SHUT_RDWR);
            }
        }
        for stream in self
            .0
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
        {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub fn is_stopping(&self) -> bool {
        self.0.stopping.load(Ordering::SeqCst)
    }
}

/// Serves until [`StopHandle::stop`]; then closes every open connection, waits
/// for their workers and removes the socket file it bound.
pub fn serve(
    service: Arc<Service>,
    listener: UnixListener,
    socket_path: &Path,
    stop: &StopHandle,
) -> Result<(), ServiceError> {
    let shared = stop.0.clone();
    *shared.listener.lock().unwrap_or_else(|e| e.into_inner()) = Some(listener.as_raw_fd());
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    let outcome = loop {
        if shared.stopping.load(Ordering::SeqCst) {
            break Ok(());
        }
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(_) if shared.stopping.load(Ordering::SeqCst) => break Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break Err(failure("SOCKET_ACCEPT_FAILED")),
        };
        if shared.stopping.load(Ordering::SeqCst) {
            break Ok(());
        }
        if shared.in_flight.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
            drop(stream);
            continue;
        }
        let Ok(registered) = stream.try_clone() else {
            continue;
        };
        let key = shared.next.fetch_add(1, Ordering::SeqCst);
        shared.in_flight.fetch_add(1, Ordering::SeqCst);
        shared
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, registered);
        let service = service.clone();
        let worker_shared = shared.clone();
        workers.retain(|worker| !worker.is_finished());
        workers.push(std::thread::spawn(move || {
            handle_connection(&service, stream);
            worker_shared
                .active
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key);
            worker_shared.in_flight.fetch_sub(1, Ordering::SeqCst);
        }));
    };
    shared.stopping.store(true, Ordering::SeqCst);
    *shared.listener.lock().unwrap_or_else(|e| e.into_inner()) = None;
    drop(listener);
    for stream in shared
        .active
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
    {
        let _ = stream.shutdown(Shutdown::Both);
    }
    for worker in workers {
        let _ = worker.join();
    }
    remove_socket(socket_path);
    outcome
}

fn remove_socket(socket_path: &Path) {
    if std::fs::symlink_metadata(socket_path).is_ok_and(|m| m.file_type().is_socket()) {
        let _ = std::fs::remove_file(socket_path);
    }
}

/// Reads one frame (up to and including the first newline within
/// `MAX_REQUEST_BYTES + 1` bytes), answers it, closes the connection.
///
/// Like the Node service it replaced, a connection that ends (or fails, or
/// idles past the deadline) before a newline and within the size limit is
/// closed without an answer; only an oversized frame is answered with
/// `REQUEST_INVALID`.
fn handle_connection(service: &Service, mut stream: UnixStream) {
    let deadline = Instant::now() + CONNECTION_DEADLINE;
    let mut frame = Zeroizing::new(Vec::with_capacity(1024));
    let mut chunk = Zeroizing::new([0u8; 4096]);
    let mut complete = false;
    while frame.len() <= MAX_REQUEST_BYTES {
        let Some(remaining) = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        else {
            break;
        };
        if stream.set_read_timeout(Some(remaining)).is_err() {
            return;
        }
        let room = MAX_REQUEST_BYTES + 1 - frame.len();
        let read = match stream.read(&mut chunk[..room.min(4096)]) {
            // Truncated input: Node's socket ends with no answer.
            Ok(0) => return,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        frame.extend_from_slice(&chunk[..read]);
        if let Some(newline) = frame.iter().position(|b| *b == b'\n') {
            frame.truncate(newline + 1);
            complete = true;
            break;
        }
    }
    let response = if complete && frame.len() <= MAX_REQUEST_BYTES {
        service.process(&frame)
    } else {
        invalid_request()
    };
    let mut line = response.to_json();
    line.push(b'\n');
    let Some(remaining) = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
    else {
        return;
    };
    if stream.set_write_timeout(Some(remaining)).is_ok() {
        let _ = stream.write_all(&line);
        let _ = stream.flush();
    }
}

/// Sends one `health` request and returns the active revision when the
/// service answers `ok` as the root-controlled provider.
pub fn health_check(socket_path: &Path) -> Option<u64> {
    let mut stream = UnixStream::connect(socket_path).ok()?;
    stream.set_read_timeout(Some(CONNECTION_DEADLINE)).ok()?;
    stream.set_write_timeout(Some(CONNECTION_DEADLINE)).ok()?;
    stream
        .write_all(b"{\"version\":1,\"id\":\"health-check\",\"operation\":\"health\"}\n")
        .ok()?;
    let mut body = Vec::new();
    (&mut stream)
        .take(MAX_REQUEST_BYTES as u64)
        .read_to_end(&mut body)
        .ok()?;
    let text = std::str::from_utf8(&body).ok()?;
    let response = crate::json::parse(text.trim_end()).ok()?;
    if response.get("ok") != Some(&crate::json::Value::Bool(true))
        || response
            .get("id")
            .and_then(crate::json::Value::as_text)
            .as_deref()
            != Some("health-check")
    {
        return None;
    }
    let result = response.get("result")?;
    if result.get("provider")?.as_text().as_deref() != Some(crate::service::PROVIDER) {
        return None;
    }
    match result.get("activeRevision")? {
        crate::json::Value::Number(literal) => literal.parse::<u64>().ok().filter(|r| *r > 0),
        _ => None,
    }
}

/// Socket path from the environment, with the production default.
pub fn socket_from_env() -> PathBuf {
    std::env::var_os("WF_KEY_SERVICE_SOCKET")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(crate::DEFAULT_SOCKET))
}
