//! `data_dir/node.json`: the node's identity, minted once and never silently replaced.

use meshuptime_application::Clock;
use meshuptime_domain::ids::{ActorId, NodeId};
use meshuptime_domain::time::TimestampMs;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const FILE: &str = "node.json";
const VERIFIED_SYNC: &str = "verified-sync.actor";
const FORMAT_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeIdentity {
    pub node_id: NodeId,
    pub created_at: TimestampMs,
    /// The Corrosion actor (site id) this node last wrote with; a change means the local
    /// database was wiped or replaced.
    pub last_actor_id: Option<ActorId>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityFile {
    version: u32,
    node_id: NodeId,
    created_at_ms: i64,
    last_actor_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActorChange {
    /// No actor recorded before: a new node, or a node upgraded from a build without binding.
    First,
    Same,
    /// The local Corrosion database is not the one this node used before.
    Changed {
        previous: ActorId,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum MeshError {
    #[error("cannot use data directory {path}: {source}")]
    DataDir {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error(
        "node identity file {path} is unreadable ({reason}). Restore it from a backup; delete it only to deliberately join as a new node"
    )]
    CorruptIdentity { path: PathBuf, reason: String },
    #[error(
        "configured node.id {configured} does not match {persisted} stored in {path}. Fix the configuration, or move the data directory away to start as a new node"
    )]
    IdentityMismatch {
        path: PathBuf,
        configured: NodeId,
        persisted: NodeId,
    },
}

fn read_file(path: &Path) -> Result<Option<NodeIdentity>, MeshError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(MeshError::DataDir {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let corrupt = |reason: String| MeshError::CorruptIdentity {
        path: path.to_path_buf(),
        reason,
    };
    let file: IdentityFile = serde_json::from_str(&text).map_err(|e| corrupt(e.to_string()))?;
    if file.version != FORMAT_VERSION {
        return Err(corrupt(format!(
            "unsupported format version {}",
            file.version
        )));
    }
    let last_actor_id = match file.last_actor_id {
        Some(a) => Some(ActorId::parse(&a).map_err(|e| corrupt(e.to_string()))?),
        None => None,
    };
    Ok(Some(NodeIdentity {
        node_id: file.node_id,
        created_at: TimestampMs(file.created_at_ms),
        last_actor_id,
    }))
}

fn write_file(dir: &Path, identity: &NodeIdentity) -> Result<(), MeshError> {
    let io = |source: std::io::Error| MeshError::DataDir {
        path: dir.to_path_buf(),
        source,
    };
    let file = IdentityFile {
        version: FORMAT_VERSION,
        node_id: identity.node_id,
        created_at_ms: identity.created_at.0,
        last_actor_id: identity
            .last_actor_id
            .as_ref()
            .map(|a| a.as_str().to_string()),
    };
    let json = serde_json::to_string_pretty(&file).map_err(|e| io(std::io::Error::other(e)))?;
    write_atomic(dir, FILE, format!("{json}\n").as_bytes()).map_err(io)
}

pub(crate) fn verified_sync(dir: &Path, actor: &ActorId) -> bool {
    std::fs::read_to_string(dir.join(VERIFIED_SYNC)).is_ok_and(|value| value == actor.as_str())
}

pub(crate) fn record_verified_sync(dir: &Path, actor: &ActorId) -> std::io::Result<()> {
    write_atomic(dir, VERIFIED_SYNC, actor.as_str().as_bytes())
}

/// fsync + rename: on restart either the old receipt or the new one is visible.
fn write_atomic(dir: &Path, name: &str, contents: &[u8]) -> std::io::Result<()> {
    let tmp = dir.join(format!("{name}.tmp"));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(contents)?;
    f.sync_all()?;
    std::fs::rename(&tmp, dir.join(name))?;
    std::fs::File::open(dir)?.sync_all()
}

/// Read an existing identity without reserving an id for an unsuccessful enrollment.
pub fn load_identity(data_dir: &Path) -> Result<Option<NodeIdentity>, MeshError> {
    read_file(&data_dir.join(FILE))
}

/// Persist the first identity or verify the identity already on disk.
pub fn load_or_create_identity(
    data_dir: &Path,
    configured: Option<NodeId>,
    clock: &dyn Clock,
) -> Result<NodeIdentity, MeshError> {
    std::fs::create_dir_all(data_dir).map_err(|source| MeshError::DataDir {
        path: data_dir.to_path_buf(),
        source,
    })?;
    let path = data_dir.join(FILE);
    if let Some(existing) = read_file(&path)? {
        if let Some(configured) = configured
            && configured != existing.node_id
        {
            return Err(MeshError::IdentityMismatch {
                path,
                configured,
                persisted: existing.node_id,
            });
        }
        return Ok(existing);
    }
    let identity = NodeIdentity {
        node_id: configured.unwrap_or_else(|| NodeId::from_uuid(Uuid::now_v7())),
        created_at: clock.now(),
        last_actor_id: None,
    };
    write_file(data_dir, &identity)?;
    Ok(identity)
}

/// Record the Corrosion actor this node now writes with and report how it changed.
pub fn record_actor(data_dir: &Path, actor: &ActorId) -> Result<ActorChange, MeshError> {
    let path = data_dir.join(FILE);
    let mut identity = read_file(&path)?.ok_or_else(|| MeshError::CorruptIdentity {
        path: path.clone(),
        reason: "missing; it is created at startup".into(),
    })?;
    let change = match identity.last_actor_id.take() {
        None => ActorChange::First,
        Some(previous) if &previous == actor => ActorChange::Same,
        Some(previous) => ActorChange::Changed { previous },
    };
    if change != ActorChange::Same {
        identity.last_actor_id = Some(actor.clone());
        write_file(data_dir, &identity)?;
    }
    Ok(change)
}
