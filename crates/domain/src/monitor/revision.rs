//! Immutable monitor revisions (ADR-0005).

use crate::ids::{MonitorId, NodeId, OperationId, PrincipalId, RevisionId, SpecHash};
use crate::monitor::spec::MonitorSpec;
use crate::time::{RevisionClock, TimestampMs};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RevisionKind {
    Create,
    Update,
    Delete,
    /// Written by a newer application version; this build cannot interpret it.
    Unknown,
}

impl RevisionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Update => "update",
            Self::Delete => "delete",
            Self::Unknown => "unknown",
        }
    }

    /// Any unrecognized value maps to `Unknown` (forward compatibility).
    pub fn parse(s: &str) -> Self {
        match s {
            "create" => Self::Create,
            "update" => Self::Update,
            "delete" => Self::Delete,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevisionBody {
    Spec {
        spec: Box<MonitorSpec>,
        spec_hash: SpecHash,
    },
    Tombstone,
    /// A revision this build cannot interpret (newer spec version or kind). It still takes
    /// part in head selection so every node agrees on the head; it is served read-only.
    Unsupported {
        spec_version: u32,
        spec_hash: SpecHash,
    },
    /// A revision of a known version whose spec fails this build's parsing or validation
    /// (rules change between builds). It takes part in head selection like any other, so
    /// every build agrees on the head; this build cannot run it, but a client may replace it.
    Unreadable {
        spec_version: u32,
        spec_hash: SpecHash,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Author {
    pub node_id: NodeId,
    pub principal: PrincipalId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorRevision {
    pub revision_id: RevisionId,
    pub monitor_id: MonitorId,
    pub parent: Option<RevisionId>,
    pub clock: RevisionClock,
    pub kind: RevisionKind,
    pub body: RevisionBody,
    pub author: Author,
    pub op_id: Option<OperationId>,
    pub created_at: TimestampMs,
}

/// What a revision says, independent of who wrote it or when: the hash of its stored spec,
/// or a tombstone. It never depends on whether this build can read the spec, so builds agree
/// on conflicts. Two revisions with the same key are not in conflict.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ContentKey {
    Spec(SpecHash),
    Tombstone,
}

impl RevisionBody {
    pub fn content_key(&self) -> ContentKey {
        match self {
            RevisionBody::Spec { spec_hash, .. }
            | RevisionBody::Unsupported { spec_hash, .. }
            | RevisionBody::Unreadable { spec_hash, .. } => ContentKey::Spec(spec_hash.clone()),
            RevisionBody::Tombstone => ContentKey::Tombstone,
        }
    }
}

impl MonitorRevision {
    pub fn content_key(&self) -> ContentKey {
        self.body.content_key()
    }

    pub fn is_tombstone(&self) -> bool {
        matches!(self.body, RevisionBody::Tombstone)
    }

    pub fn spec(&self) -> Option<&MonitorSpec> {
        match &self.body {
            RevisionBody::Spec { spec, .. } => Some(spec),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_key_is_the_hash_whatever_this_build_can_read() {
        let h = SpecHash::parse(&"a".repeat(64)).unwrap();
        let keys = [
            RevisionBody::Unsupported {
                spec_version: 2,
                spec_hash: h.clone(),
            }
            .content_key(),
            RevisionBody::Unreadable {
                spec_version: 1,
                spec_hash: h.clone(),
                reason: "x".into(),
            }
            .content_key(),
        ];
        assert!(
            keys.iter().all(|k| *k == ContentKey::Spec(h.clone())),
            "{keys:?}"
        );
        assert_ne!(RevisionBody::Tombstone.content_key(), ContentKey::Spec(h));
    }
}
