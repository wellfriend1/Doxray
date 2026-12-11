//! Host-provided execution limits and process-group telemetry.

use std::path::Path;

use crate::RunError;
use crate::store::Result;

pub(crate) fn reserve_disk(directory: &Path, estimated_bytes: u64) -> Result<()> {
    if !has_disk_headroom(directory, estimated_bytes)? {
        return Err(RunError::Conflict(
            "awaiting_disk: free space is below the required headroom".into(),
        ));
    }
    Ok(())
}

pub(crate) fn has_disk_headroom(directory: &Path, estimated_bytes: u64) -> Result<bool> {
    let Some(floor) = std::env::var_os("DOXRAY_MIN_FREE_BYTES") else {
        return Ok(true);
    };
    let floor = floor
        .to_str()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|floor| *floor != 0)
        .ok_or_else(|| RunError::Invalid("DOXRAY_MIN_FREE_BYTES must be positive bytes".into()))?;
    available(directory, floor.saturating_add(estimated_bytes))
}

#[cfg(feature = "providers")]
pub(crate) fn reserve_memory() -> Result<()> {
    if !has_memory_headroom()? {
        return Err(RunError::Conflict(
            "awaiting_memory: process group has insufficient memory headroom".into(),
        ));
    }
    Ok(())
}

#[cfg(any(feature = "providers", all(unix, feature = "quorum")))]
pub(crate) fn has_memory_headroom() -> Result<bool> {
    let Some(headroom) = std::env::var_os("DOXRAY_MIN_MEMORY_HEADROOM_BYTES") else {
        return Ok(true);
    };
    let headroom = headroom
        .to_str()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| {
            RunError::Invalid("DOXRAY_MIN_MEMORY_HEADROOM_BYTES must be positive bytes".into())
        })?;
    memory_headroom(headroom)
}

#[cfg(all(target_os = "linux", any(feature = "providers", feature = "quorum")))]
fn memory_headroom(required: u64) -> Result<bool> {
    let root = cgroup_root()
        .ok_or_else(|| RunError::Invalid("memory admission requires a visible cgroup v2".into()))?;
    let current = cgroup_u64(&root, "memory.current");
    let maximum = cgroup_u64(&root, "memory.max");
    match current.zip(maximum) {
        Some((current, limit)) => Ok(limit.saturating_sub(current) >= required),
        None => Err(RunError::Invalid(
            "memory admission requires a finite cgroup v2 memory.max".into(),
        )),
    }
}

#[cfg(all(
    not(target_os = "linux"),
    any(feature = "providers", all(unix, feature = "quorum"))
))]
fn memory_headroom(_: u64) -> Result<bool> {
    Err(RunError::Invalid(
        "configured memory headroom requires Linux cgroup v2".into(),
    ))
}

#[cfg(target_os = "linux")]
fn available(directory: &Path, minimum: u64) -> Result<bool> {
    let state = rustix::fs::statvfs(directory).map_err(std::io::Error::from)?;
    Ok(state.f_bavail.saturating_mul(state.f_frsize) >= minimum)
}

#[cfg(not(target_os = "linux"))]
fn available(_: &Path, _: u64) -> Result<bool> {
    Err(RunError::Invalid(
        "configured disk headroom requires Linux statvfs".into(),
    ))
}

#[cfg(all(feature = "http", target_os = "linux"))]
pub(crate) fn metrics(output: &mut String, storage: &Path) {
    use std::fmt::Write;
    if let Ok(disk) = rustix::fs::statvfs(storage) {
        for (metric, value) in [
            (
                "available_bytes",
                disk.f_bavail.saturating_mul(disk.f_frsize),
            ),
            ("available_inodes", disk.f_favail),
        ] {
            let _ = writeln!(
                output,
                "# TYPE doxray_storage_{metric} gauge\ndoxray_storage_{metric} {value}"
            );
        }
    }
    let Some(root) = cgroup_root() else { return };
    for (name, file) in [
        ("memory_current_bytes", "memory.current"),
        ("memory_peak_bytes", "memory.peak"),
        ("memory_limit_bytes", "memory.max"),
    ] {
        if let Some(value) = cgroup_u64(&root, file) {
            let _ = writeln!(
                output,
                "# TYPE doxray_cgroup_{name} gauge\ndoxray_cgroup_{name} {value}"
            );
        }
    }
    if let Some(cpu) = read_gauge(&root.join("cpu.stat")).and_then(|value| {
        value
            .lines()
            .find_map(|line| line.strip_prefix("usage_usec ")?.parse::<u64>().ok())
    }) {
        let _ = writeln!(
            output,
            "# TYPE doxray_cgroup_cpu_seconds_total counter\ndoxray_cgroup_cpu_seconds_total {}.{:06}",
            cpu / 1_000_000,
            cpu % 1_000_000,
        );
    }
    if let Some(io) = read_gauge(&root.join("io.stat")) {
        for (metric, prefix) in [("read", "rbytes="), ("written", "wbytes=")] {
            let bytes = io
                .split_whitespace()
                .filter_map(|value| value.strip_prefix(prefix)?.parse::<u64>().ok())
                .fold(0_u64, u64::saturating_add);
            let _ = writeln!(
                output,
                "# TYPE doxray_cgroup_{metric}_bytes_total counter\ndoxray_cgroup_{metric}_bytes_total {bytes}"
            );
        }
    }
}

#[cfg(all(
    target_os = "linux",
    any(feature = "http", feature = "providers", feature = "quorum")
))]
fn read_gauge(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut value = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(32 << 10)
        .read_to_string(&mut value)
        .ok()?;
    Some(value)
}

#[cfg(all(
    target_os = "linux",
    any(feature = "http", feature = "providers", feature = "quorum")
))]
fn cgroup_u64(root: &Path, name: &str) -> Option<u64> {
    read_gauge(&root.join(name))?.trim().parse().ok()
}

#[cfg(all(
    target_os = "linux",
    any(feature = "http", feature = "providers", feature = "quorum")
))]
fn cgroup_root() -> Option<std::path::PathBuf> {
    use std::path::Component;
    let membership = read_gauge(Path::new("/proc/self/cgroup"))?;
    let group = Path::new(
        membership
            .lines()
            .find_map(|line| line.strip_prefix("0::/"))?,
    );
    group
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
        .then(|| Path::new("/sys/fs/cgroup").join(group))
}
