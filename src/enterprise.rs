//! Host-owned tenant registry and a workspace-local request audit journal.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::contracts::digest;
use crate::store::{Result, replace_json, sync_directory};
use crate::{RunError, Workspace};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Operator,
    Reader,
    Worker,
    MailGateway,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub role: Role,
    pub token_sha256: String,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tenant {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub users: BTreeMap<String, User>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_retention_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_retention_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_retention_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_weight: Option<u8>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub external_object_volume: bool,
}

#[derive(Clone)]
pub(crate) struct Principal {
    pub id: String,
    pub role: Role,
}

impl Tenant {
    pub(crate) fn principal(&self, hash: &str) -> Option<Principal> {
        let mut principal = None;
        for (id, user) in &self.users {
            if bool::from(hash.as_bytes().ct_eq(user.token_sha256.as_bytes())) {
                principal = Some(Principal {
                    id: id.clone(),
                    role: user.role,
                });
            }
        }
        for (id, role, configured) in [
            ("legacy-operator", Role::Operator, &self.operator_sha256),
            ("legacy-reader", Role::Reader, &self.reader_sha256),
        ] {
            if configured
                .as_ref()
                .is_some_and(|value| bool::from(hash.as_bytes().ct_eq(value.as_bytes())))
            {
                principal = Some(Principal {
                    id: id.into(),
                    role,
                });
            }
        }
        principal
    }
}

pub type Registry = BTreeMap<String, Tenant>;

/// The coordinator's complete durable state must be on a shared, lock-capable
/// filesystem. Refuse to start on the empty directory under a lost mount.
pub(crate) struct SharedMount {
    root: PathBuf,
    identity: String,
    pub(crate) device: u64,
    pub(crate) node: String,
}

impl SharedMount {
    #[cfg(unix)]
    pub(crate) fn open(root: &Path, node: &str) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let root = root.canonicalize()?;
        let parent = root.parent().ok_or_else(|| {
            RunError::Invalid("cluster storage needs a dedicated mount point".into())
        })?;
        let device = fs::metadata(&root)?.dev();
        if fs::metadata(parent)?.dev() == device || !identifier(node) {
            return Err(RunError::Invalid(
                "cluster mode requires a dedicated shared mount and a valid node name".into(),
            ));
        }
        let identity = cluster_identity(&root)?;
        Ok(Self {
            root,
            identity,
            device,
            node: node.into(),
        })
    }

    #[cfg(not(unix))]
    pub(crate) fn open(_: &Path, _: &str) -> Result<Self> {
        Err(RunError::Invalid(
            "shared coordinator mode requires Unix".into(),
        ))
    }

    #[cfg(unix)]
    pub(crate) fn check(&self) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        if fs::metadata(&self.root)?.dev() != self.device
            || cluster_identity(&self.root)? != self.identity
        {
            return Err(RunError::Conflict(
                "shared coordinator storage changed or is unavailable".into(),
            ));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    pub(crate) fn check(&self) -> Result<()> {
        Err(RunError::Invalid(
            "shared coordinator mode requires Unix".into(),
        ))
    }

    #[cfg(unix)]
    pub(crate) fn check_workspace(&self, path: &Path) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        if fs::metadata(path)?.dev() != self.device {
            return Err(RunError::Invalid(
                "workspace journal must reside on the cluster filesystem".into(),
            ));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    pub(crate) fn check_workspace(&self, _: &Path) -> Result<()> {
        self.check()
    }
}

#[cfg(unix)]
fn cluster_identity(root: &Path) -> Result<String> {
    use std::io::Read;
    let mut identity = String::new();
    fs::File::open(root.join("doxray-cluster-id"))?
        .take(80)
        .read_to_string(&mut identity)?;
    let identity = identity.trim_end();
    if !identifier(identity) {
        return Err(RunError::Invalid("invalid shared cluster identity".into()));
    }
    Ok(identity.into())
}

pub fn load(path: &Path) -> Result<Registry> {
    if fs::metadata(path)?.len() > 2 << 20 {
        return Err(RunError::Invalid(
            "workspace registry exceeds its size limit".into(),
        ));
    }
    let registry = crate::store::read_json(path)?;
    validate(&registry)?;
    Ok(registry)
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 40
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn validate(registry: &Registry) -> Result<()> {
    let mut hashes = BTreeSet::new();
    if registry.len() > 64
        || registry.iter().any(|(id, tenant)| {
            !identifier(id)
                || tenant.users.len() > 128
                || tenant
                    .compute_weight
                    .is_some_and(|weight| !(1..=32).contains(&weight))
                || [
                    tenant.export_retention_days,
                    tenant.source_retention_days,
                    tenant.audit_retention_days,
                ]
                .into_iter()
                .flatten()
                .any(|days| !(1..=3650).contains(&days))
                || tenant.users.keys().any(|name| {
                    !identifier(name)
                        || matches!(
                            name.as_str(),
                            "legacy-reader" | "legacy-operator" | "system-retention"
                        )
                })
                || tenant
                    .operator_sha256
                    .iter()
                    .chain(tenant.reader_sha256.iter())
                    .chain(tenant.users.values().map(|user| &user.token_sha256))
                    .any(|hash| {
                        hash.len() != 64
                            || !hash
                                .bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                            || !hashes.insert(hash)
                    })
        })
    {
        return Err(RunError::Invalid(
            "invalid workspace registry or repeated credential hash".into(),
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Update {
    Provision {
        tenant: String,
    },
    Grant {
        tenant: String,
        user: String,
        role: Role,
        token_sha256: String,
    },
    Revoke {
        tenant: String,
        user: String,
    },
    Retention {
        tenant: String,
        days: Option<u32>,
    },
    SourceRetention {
        tenant: String,
        days: Option<u32>,
    },
    AuditRetention {
        tenant: String,
        days: Option<u32>,
    },
}

pub fn update(path: &Path, operation: Update) -> Result<()> {
    let file_name = path
        .file_name()
        .ok_or_else(|| RunError::Invalid("registry must name a file".into()))?;
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let path = parent.join(file_name);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(parent.join(format!(".{}.lock", file_name.to_string_lossy())))?;
    lock.lock()?;
    let mut registry = if path.try_exists()? {
        load(&path)?
    } else {
        Registry::new()
    };
    let tenant = |registry: &mut Registry, id: &str| {
        if registry.contains_key(id) {
            Ok(())
        } else {
            Err(RunError::Invalid("provision the tenant first".into()))
        }
    };
    match operation {
        Update::Provision { tenant } => {
            registry.entry(tenant).or_default();
        }
        Update::Grant {
            tenant: id,
            user,
            role,
            token_sha256,
        } => {
            tenant(&mut registry, &id)?;
            registry
                .get_mut(&id)
                .unwrap()
                .users
                .insert(user, User { role, token_sha256 });
        }
        Update::Revoke { tenant: id, user } => {
            tenant(&mut registry, &id)?;
            registry.get_mut(&id).unwrap().users.remove(&user);
        }
        Update::Retention { tenant: id, days } => {
            tenant(&mut registry, &id)?;
            registry.get_mut(&id).unwrap().export_retention_days = days;
        }
        Update::SourceRetention { tenant: id, days } => {
            tenant(&mut registry, &id)?;
            registry.get_mut(&id).unwrap().source_retention_days = days;
        }
        Update::AuditRetention { tenant: id, days } => {
            tenant(&mut registry, &id)?;
            registry.get_mut(&id).unwrap().audit_retention_days = days;
        }
    }
    validate(&registry)?;
    replace_json(&path, &registry)
}

pub(crate) fn retire_data(workspace: &Workspace, tenant: &Tenant) -> Result<()> {
    let before = tenant.source_retention_days.and_then(|days| {
        SystemTime::now().checked_sub(Duration::from_secs(u64::from(days) * 86_400))
    });
    if workspace.retire_sources(before)? {
        let actor = Principal {
            id: "system-retention".into(),
            role: Role::Operator,
        };
        audit(
            workspace,
            &actor,
            "RETIRE",
            "source-objects",
            "source-retention",
            Some(200),
        )?;
    }
    if let Some(days) = tenant.audit_retention_days {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| RunError::Invalid("host clock is outside the supported range".into()))?;
        let keep_from = (now.as_secs() / 86_400).saturating_sub(u64::from(days));
        if let Some((base, _lock)) = audit_dir(workspace, false)? {
            for entry in fs::read_dir(&base)? {
                let entry = entry?;
                let name = entry.file_name();
                let day = name
                    .to_str()
                    .and_then(|name| name.strip_suffix(".jsonl"))
                    .filter(|name| name.len() == 8 && name.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|day| day.parse::<u64>().ok());
                if day.is_some_and(|day| day < keep_from) && entry.file_type()?.is_file() {
                    fs::remove_file(entry.path())?;
                }
            }
            sync_directory(&base)?;
        }
    }
    Ok(())
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Hold {
    pub active: bool,
    pub reason: String,
}

pub fn set_hold(workspace: &Workspace, hold: Hold) -> Result<Hold> {
    let reason = hold.reason.trim();
    if reason.is_empty() || reason.len() > 1024 || reason.chars().any(char::is_control) {
        return Err(RunError::Invalid(
            "a legal hold update requires a short reason".into(),
        ));
    }
    let guard = workspace.retention_lock()?;
    guard.lock()?;
    workspace.check_erased()?;
    replace_json(&workspace.root().join("legal-hold.json"), &hold)?;
    Ok(hold)
}

pub fn legal_hold(workspace: &Workspace) -> Result<Option<Hold>> {
    workspace.check_storage()?;
    crate::store::read_optional_json(&workspace.root().join("legal-hold.json"))
}

#[derive(Deserialize, Serialize)]
pub struct Erasure {
    request: String,
    complete: bool,
}

/// Maintenance command for an offline workspace. Host backups, copied
/// snapshots, provider copies, and storage media are administered separately.
pub fn erase(root: &Path, registry: &Path, id: &str, request: &str) -> Result<Erasure> {
    crate::store::check_key(request)?;
    let tenant = load(registry)?
        .remove(id)
        .ok_or_else(|| RunError::Invalid("unknown workspace for erasure".into()))?;
    let path = root.canonicalize()?.join(id);
    if path.canonicalize()? != path || !path.is_dir() {
        return Err(RunError::Invalid(
            "erasure requires a direct workspace directory".into(),
        ));
    }
    let mut workspace = Workspace::open(path)?;
    if tenant.external_object_volume {
        workspace = workspace.require_external_object_volume()?;
    }
    let retention = workspace.retention_lock()?;
    retention.lock()?;
    let _workspace = workspace.lock_for_maintenance()?;
    let path = workspace.root().join("erasure.json");
    let mut erasure = match crate::store::read_optional_json::<Erasure>(&path)? {
        Some(prior) if prior.request == request => prior,
        Some(_) => {
            return Err(RunError::Conflict(
                "erasure request ID does not match".into(),
            ));
        }
        None => {
            if legal_hold(&workspace)?.is_some_and(|hold| hold.active) {
                return Err(RunError::Conflict("a legal hold prevents erasure".into()));
            }
            let erasure = Erasure {
                request: request.into(),
                complete: false,
            };
            crate::store::write_json_new(&path, &erasure)?;
            erasure
        }
    };
    if !erasure.complete {
        workspace.erase_workspace_files()?;
        erasure.complete = true;
        replace_json(&path, &erasure)?;
    }
    Ok(erasure)
}

fn audit_dir(workspace: &Workspace, create: bool) -> Result<Option<(PathBuf, fs::File)>> {
    let base = workspace.root().join("audit-v1");
    if create {
        fs::create_dir_all(&base)?;
    } else if !base.try_exists()? {
        return Ok(None);
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(base.join("audit.lock"))?;
    lock.lock()?;
    Ok(Some((base, lock)))
}

pub(crate) fn audit(
    workspace: &Workspace,
    actor: &Principal,
    method: &str,
    route: &str,
    request: &str,
    status: Option<u16>,
) -> Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| RunError::Invalid("host clock is outside the supported range".into()))?
        .as_millis();
    let (base, _lock) = audit_dir(workspace, true)?.expect("created audit directory");
    let mut journal = OpenOptions::new()
        .create(true)
        .append(true)
        .open(base.join(format!("{:08}.jsonl", now / 86_400_000)))?;
    let mut line = serde_json::to_vec(&serde_json::json!({
        "time_unix_ms": now, "actor": actor.id, "role": actor.role,
        "request": request, "method": method, "target_sha256": digest(route), "status": status,
    }))?;
    line.push(b'\n');
    journal.write_all(&line)?;
    journal.sync_data()?;
    sync_directory(&base)?;
    Ok(())
}
