//! The durable local cache under `data_dir/mesh/`: what a node needs to rejoin the mesh when
//! its database, or every peer it knew, is unavailable.
//!
//! Cached peer addresses are connection hints, never authorization: every connection
//! re-verifies the peer's certificate chain, the revocation list and the registry.

use crate::MemberRole;
use meshuptime_domain::ids::NodeId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::Write as _;
use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const STATE_VERSION: u32 = 1;
/// Peers remembered at most; the oldest verification is forgotten first.
pub const MAX_PEERS: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("{path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{path}: not a mesh state file: {message}")]
    Parse { path: String, message: String },
    #[error("{path}: state version {found} is not supported (this build reads {STATE_VERSION})")]
    Version { path: String, found: u32 },
}

/// Where a node keeps its mesh files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeshPaths {
    root: PathBuf,
}

impl MeshPaths {
    pub fn new(data_dir: &Path) -> MeshPaths {
        MeshPaths {
            root: data_dir.join("mesh"),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn state(&self) -> PathBuf {
        self.root.join("state.json")
    }

    /// Present when this node founded the mesh: `init` created it here. Kept apart from
    /// `state.json`, which refuses unknown fields and other versions (a new field there would
    /// break a rollback). Only the founder generates a bootstrap token, and only while the mesh
    /// has no user and no bootstrap credential.
    pub fn founder_marker(&self) -> PathBuf {
        self.root.join("founder")
    }

    /// Only a freshly minted CA has no older replica to wait for. A founder using an
    /// existing authority bundle (or an older one-line marker) must go through warm-up.
    pub fn founded_new_authority(&self) -> bool {
        std::fs::read_to_string(self.founder_marker())
            .is_ok_and(|s| s.lines().nth(1) == Some("new-authority"))
    }

    /// The database on which this node last safely provisioned a bootstrap credential.
    pub fn bootstrap_actor(&self) -> PathBuf {
        self.root.join("bootstrap.actor")
    }

    /// Present once the founder's bootstrap provisioner has settled: it stored a token, or
    /// found the mesh already set up. From then on the founder never generates a token, even if
    /// its database is lost while the marker stays. A new `init` does not remove it.
    pub fn founder_settled(&self) -> PathBuf {
        self.root.join("founder.settled")
    }

    /// Locked by `meshuptime serve` while it runs (see [`ServeLock`]).
    pub fn serve_lock(&self) -> PathBuf {
        self.root.join("serve.lock")
    }

    pub fn tls_dir(&self) -> PathBuf {
        self.root.join("tls")
    }

    /// The trust bundle: the mesh CA certificate(s), PEM.
    pub fn ca_bundle(&self) -> PathBuf {
        self.tls_dir().join("ca.pem")
    }

    /// One credential generation's directory: a certificate and its key are written together
    /// in a fresh directory, and `state.json` (saved atomically) names the generation in use,
    /// so a crash mid-rotation never leaves a mismatched pair.
    pub fn credential_dir(&self, generation: u64) -> PathBuf {
        self.tls_dir().join(format!("gen-{generation}"))
    }

    pub fn node_cert(&self, generation: u64) -> PathBuf {
        self.credential_dir(generation).join("node.pem")
    }

    pub fn node_key(&self, generation: u64) -> PathBuf {
        self.credential_dir(generation).join("node.key")
    }

    pub fn crl(&self) -> PathBuf {
        self.tls_dir().join("crl.pem")
    }

    pub fn authority_dir(&self) -> PathBuf {
        self.root.join("authority")
    }

    pub fn authority_cert(&self) -> PathBuf {
        self.authority_dir().join("ca.pem")
    }

    pub fn authority_key(&self) -> PathBuf {
        self.authority_dir().join("ca.key")
    }
}

/// Where a node can be reached. Every field is a hint until a verified connection confirms it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoints {
    /// The peer protocol (mutual TLS), `host:port`.
    pub peer: Option<String>,
    /// The enrollment listener (server TLS only), `host:port`.
    pub enroll: Option<String>,
    /// The Corrosion gossip address peers dial (Corrosion dials by IP).
    pub gossip: Option<SocketAddr>,
    /// The public API base URL.
    pub api: Option<String>,
}

/// A peer this node verified, kept as a connection hint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerHint {
    pub node_id: NodeId,
    pub name: String,
    pub role: MemberRole,
    pub endpoints: Endpoints,
    pub region: String,
    pub zone: Option<String>,
    /// When a verified connection last confirmed these endpoints (Unix ms).
    pub verified_at_ms: i64,
    /// The peer said it holds the certificate authority (it can enroll and renew).
    #[serde(default)]
    pub authority: bool,
}

/// The node's current certificate.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertificateState {
    pub serial_hex: String,
    /// Unix seconds.
    pub not_before: i64,
    /// Unix seconds.
    pub not_after: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeshState {
    pub version: u32,
    pub cluster_id: Uuid,
    pub node_id: NodeId,
    pub name: String,
    pub role: MemberRole,
    pub region: String,
    pub policy_version: u32,
    /// Increments with every certificate this node receives.
    pub credential_generation: u64,
    /// This node holds the CA key (`authority/ca.key`).
    pub authority: bool,
    pub endpoints: Endpoints,
    /// Authorized database bootstrap peers, from enrollment and reconciliation.
    pub bootstrap: Vec<PeerHint>,
    /// Previously authenticated peers.
    pub peers: Vec<PeerHint>,
    /// Revocations this node has seen; sticky, so a stale cache can never re-admit a peer.
    pub revoked: BTreeSet<NodeId>,
    pub certificate: CertificateState,
    pub crl_number: Option<u64>,
    /// SHA-256 of the last Corrosion configuration that was verified healthy.
    pub corrosion_config_sha256: Option<String>,
    pub updated_at_ms: i64,
}

impl MeshState {
    /// Enrollment endpoints for a package: this node's first, then authorities, then other
    /// members this node verified.
    pub fn enrollment_endpoints(&self) -> Vec<String> {
        let mut endpoints: Vec<String> = self.endpoints.enroll.clone().into_iter().collect();
        let mut peers = self.peers.clone();
        peers.sort_by_key(|p| (!p.authority, std::cmp::Reverse(p.verified_at_ms)));
        for peer in peers {
            if let Some(e) = peer.endpoints.enroll
                && !endpoints.contains(&e)
            {
                endpoints.push(e);
            }
        }
        endpoints
    }

    /// The saved state, or `None` when this node has never initialized or joined a mesh.
    pub fn load(paths: &MeshPaths) -> Result<Option<MeshState>, StateError> {
        let path = paths.state();
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(StateError::Io {
                    path: path.display().to_string(),
                    source,
                });
            }
        };
        let probe: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| StateError::Parse {
                path: path.display().to_string(),
                message: e.to_string(),
            })?;
        let found = probe
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if found != u64::from(STATE_VERSION) {
            return Err(StateError::Version {
                path: path.display().to_string(),
                found: u32::try_from(found).unwrap_or(u32::MAX),
            });
        }
        serde_json::from_value(probe)
            .map(Some)
            .map_err(|e| StateError::Parse {
                path: path.display().to_string(),
                message: e.to_string(),
            })
    }

    /// Writes the state atomically with mode 0600.
    pub fn save(&self, paths: &MeshPaths) -> Result<(), StateError> {
        let path = paths.state();
        let json = serde_json::to_vec_pretty(self).map_err(|e| StateError::Parse {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
        write_atomic(&path, &json, 0o600).map_err(|source| StateError::Io {
            path: path.display().to_string(),
            source,
        })
    }

    pub fn is_revoked(&self, node: NodeId) -> bool {
        self.revoked.contains(&node)
    }

    /// Records a revocation and forgets the peer everywhere it was cached.
    pub fn revoke(&mut self, node: NodeId) {
        self.revoked.insert(node);
        self.peers.retain(|p| p.node_id != node);
        self.bootstrap.retain(|p| p.node_id != node);
    }

    /// Remembers a verified peer, replacing what was known about it. Revoked peers and this
    /// node itself are never cached; the cache keeps the most recently verified peers.
    pub fn remember_peer(&mut self, hint: PeerHint) {
        if hint.node_id == self.node_id || self.is_revoked(hint.node_id) {
            return;
        }
        self.peers.retain(|p| p.node_id != hint.node_id);
        self.peers.push(hint);
        if self.peers.len() > MAX_PEERS {
            self.peers
                .sort_by_key(|p| std::cmp::Reverse(p.verified_at_ms));
            self.peers.truncate(MAX_PEERS);
        }
        self.peers.sort_by_key(|p| p.node_id);
    }
}

/// Writes `contents` to `path` atomically: a private temporary file in the same directory,
/// flushed to disk, then renamed over the target, and the directory flushed.
pub fn write_atomic(path: &Path, contents: &[u8], mode: u32) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        std::fs::File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Held by `meshuptime serve` for as long as it runs. Commands that rewrite this node's mesh
/// state (`init`, `join`, `authority import`) take it too, so they refuse while serve runs:
/// its controller keeps the state in memory and would write over theirs. An exclusive
/// advisory lock (`flock`), released when the holder exits, even by a crash.
#[derive(Debug)]
pub struct ServeLock {
    _file: std::fs::File,
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("`meshuptime serve` is running on this data directory: stop it first")]
    Held,
    #[error("{0}")]
    Io(String),
}

impl ServeLock {
    pub fn acquire(paths: &MeshPaths) -> Result<ServeLock, LockError> {
        let path = paths.serve_lock();
        let io = |e: std::io::Error| LockError::Io(format!("{}: {e}", path.display()));
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(io)?;
        match file.try_lock() {
            Ok(()) => Ok(ServeLock { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(LockError::Held),
            Err(std::fs::TryLockError::Error(e)) => Err(io(e)),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn the_serve_lock_is_exclusive_and_released_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let paths = MeshPaths::new(dir.path());
        let held = ServeLock::acquire(&paths).unwrap();
        assert!(matches!(ServeLock::acquire(&paths), Err(LockError::Held)));
        drop(held);
        let _again = ServeLock::acquire(&paths).unwrap();
    }

    pub(crate) fn sample() -> MeshState {
        MeshState {
            version: STATE_VERSION,
            cluster_id: Uuid::now_v7(),
            node_id: NodeId::from_uuid(Uuid::now_v7()),
            name: "node-a".into(),
            role: MemberRole::Full,
            region: "eu".into(),
            policy_version: 1,
            credential_generation: 1,
            authority: true,
            endpoints: Endpoints {
                peer: Some("10.0.0.1:8790".into()),
                enroll: Some("10.0.0.1:8791".into()),
                gossip: Some("10.0.0.1:8787".parse().unwrap()),
                api: Some("http://10.0.0.1:8080".into()),
            },
            bootstrap: vec![],
            peers: vec![],
            revoked: BTreeSet::new(),
            certificate: CertificateState {
                serial_hex: "4f00".into(),
                not_before: 1,
                not_after: 2,
            },
            crl_number: None,
            corrosion_config_sha256: None,
            updated_at_ms: 1,
        }
    }

    fn hint(state: &MeshState, verified_at_ms: i64) -> PeerHint {
        let _ = state;
        PeerHint {
            node_id: NodeId::from_uuid(Uuid::now_v7()),
            name: "peer".into(),
            role: MemberRole::Full,
            endpoints: Endpoints::default(),
            region: "eu".into(),
            zone: None,
            verified_at_ms,
            authority: false,
        }
    }

    #[test]
    fn state_round_trips_and_writes_atomically_with_private_mode() {
        let dir = tempfile::tempdir().unwrap();
        let paths = MeshPaths::new(dir.path());
        assert_eq!(MeshState::load(&paths).unwrap(), None);
        let mut state = sample();
        state.save(&paths).unwrap();
        assert_eq!(MeshState::load(&paths).unwrap(), Some(state.clone()));
        let mode = std::fs::metadata(paths.state())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        state.credential_generation = 2;
        state.save(&paths).unwrap();
        assert_eq!(
            MeshState::load(&paths)
                .unwrap()
                .unwrap()
                .credential_generation,
            2
        );
        // No temporary file is left behind.
        let leftovers: Vec<_> = std::fs::read_dir(paths.root())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn unknown_versions_and_garbage_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let paths = MeshPaths::new(dir.path());
        let mut value = serde_json::to_value(sample()).unwrap();
        value["version"] = 2.into();
        write_atomic(&paths.state(), value.to_string().as_bytes(), 0o600).unwrap();
        assert!(matches!(
            MeshState::load(&paths),
            Err(StateError::Version { found: 2, .. })
        ));
        write_atomic(&paths.state(), b"{", 0o600).unwrap();
        assert!(matches!(
            MeshState::load(&paths),
            Err(StateError::Parse { .. })
        ));
    }

    #[test]
    fn revoked_peers_are_forgotten_and_never_cached_again() {
        let mut state = sample();
        let peer = hint(&state, 10);
        state.remember_peer(peer.clone());
        state.bootstrap.push(peer.clone());
        state.revoke(peer.node_id);
        assert!(state.peers.is_empty() && state.bootstrap.is_empty());
        state.remember_peer(peer.clone());
        assert!(state.peers.is_empty(), "a revoked peer came back");
        // This node never caches itself.
        let mut me = hint(&state, 10);
        me.node_id = state.node_id;
        state.remember_peer(me);
        assert!(state.peers.is_empty());
    }

    #[test]
    fn the_peer_cache_is_bounded_to_the_most_recently_verified() {
        let mut state = sample();
        for i in 0..(MAX_PEERS as i64 + 10) {
            state.remember_peer(hint(&state, i));
        }
        assert_eq!(state.peers.len(), MAX_PEERS);
        let oldest_kept = state.peers.iter().map(|p| p.verified_at_ms).min().unwrap();
        assert_eq!(oldest_kept, 10);
        // Re-verifying a peer replaces its entry rather than adding one.
        let mut again = state.peers[0].clone();
        again.verified_at_ms = 1_000;
        state.remember_peer(again.clone());
        assert_eq!(state.peers.len(), MAX_PEERS);
        assert!(state.peers.contains(&again));
    }
}
