//! Monitor configuration use cases over immutable revisions (ADR-0005, ADR-0006).

use crate::errors::{read_error, write_error};
use crate::idempotency::{keyed_monitor_id, op_id};
use crate::{AppError, Clock, IdGenerator, KeyedLocks, RequestContext};
use meshuptime_domain::ids::{MonitorId, OperationId, RevisionId};
use meshuptime_domain::monitor::{
    Author, CompactionPolicy, ContentKey, MonitorRevision, MonitorSpec, MonitorType, RevisionBody,
    RevisionKind, RevisionMeta, canonical_json, leaves_of, plan_compaction, select_head, spec_hash,
    validate_spec,
};
use meshuptime_domain::time::{RevisionClock, TimestampMs, next_clock};
use meshuptime_observability::names::REVISIONS_COMPACTED_TOTAL;
use meshuptime_storage::{
    HistoryKey, KeysetPage, Loaded, MonitorIdentity, MonitorRepository, MonitorRevisionRepository,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::OwnedMutexGuard;

/// Pages of `limit` identities scanned at most by one filtered `list` call.
const MAX_LIST_SCAN_PAGES: usize = 10;
/// Monitors loaded per page by compaction.
const COMPACTION_PAGE: u32 = 100;

/// A monitor as this node currently sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct MonitorView {
    pub identity: MonitorIdentity,
    /// The selected head: max (clock, revision_id) among the leaves of the valid revisions.
    pub head: MonitorRevision,
    /// Other leaves with different content that are newer than the head's parent.
    pub conflicts: Vec<MonitorRevision>,
    /// The head was written by a newer build; this build serves it but cannot change it.
    pub read_only: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MonitorFilter {
    pub monitor_type: Option<MonitorType>,
    pub enabled: Option<bool>,
}

impl MonitorFilter {
    fn matches(&self, head: &MonitorRevision) -> bool {
        if self.monitor_type.is_none() && self.enabled.is_none() {
            return true;
        }
        // A head from a newer build has no spec this build can filter on.
        head.spec().is_some_and(|spec| {
            self.monitor_type
                .is_none_or(|t| spec.check.monitor_type() == t)
                && self.enabled.is_none_or(|e| spec.enabled == e)
        })
    }
}

pub struct MonitorService {
    monitors: Arc<dyn MonitorRepository>,
    revisions: Arc<dyn MonitorRevisionRepository>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
    locks: KeyedLocks,
    /// Where the next compaction run resumes; the lock also keeps runs from overlapping.
    compaction_cursor: tokio::sync::Mutex<Option<String>>,
}

/// Revisions that passed validation (the store already counted the others).
fn valid(loaded: Vec<Loaded<MonitorRevision>>) -> Vec<MonitorRevision> {
    loaded.into_iter().filter_map(Result::ok).collect()
}

fn view_of(identity: MonitorIdentity, revisions: &[MonitorRevision]) -> Option<MonitorView> {
    let leaves = leaves_of(revisions);
    let selected = select_head(&leaves)?;
    Some(MonitorView {
        identity,
        read_only: matches!(selected.head.body, RevisionBody::Unsupported { .. }),
        head: selected.head.clone(),
        conflicts: selected.conflicts.into_iter().cloned().collect(),
    })
}

fn clock_after(parent: Option<RevisionClock>, now: TimestampMs) -> Result<RevisionClock, AppError> {
    next_clock(parent, now).map_err(|e| AppError::Internal(format!("revision clock: {e}")))
}

impl MonitorService {
    pub fn new(
        monitors: Arc<dyn MonitorRepository>,
        revisions: Arc<dyn MonitorRevisionRepository>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> Self {
        MonitorService {
            monitors,
            revisions,
            clock,
            ids,
            locks: KeyedLocks::new(),
            compaction_cursor: tokio::sync::Mutex::new(None),
        }
    }

    async fn op_lock(&self, op: Option<&OperationId>) -> Option<OwnedMutexGuard<()>> {
        match op {
            Some(op) => Some(self.locks.lock(&format!("op:{}", op.as_str())).await),
            None => None,
        }
    }

    async fn monitor_lock(&self, id: MonitorId) -> OwnedMutexGuard<()> {
        self.locks.lock(&format!("monitor:{id}")).await
    }

    /// The monitor's identity and selected head, deleted or not; `None` when unknown.
    async fn load(&self, id: MonitorId) -> Result<Option<MonitorView>, AppError> {
        // An identity row that fails validation counts as unknown (the store counted it).
        let Some(Ok(identity)) = self.monitors.get_identity(id).await.map_err(read_error)? else {
            return Ok(None);
        };
        let revisions = valid(
            self.revisions
                .revisions_for(&[id])
                .await
                .map_err(read_error)?,
        );
        Ok(view_of(identity, &revisions))
    }

    /// Whether this request repeats an operation that already wrote `expected` to `target`.
    /// A key that already wrote anything else is reused.
    async fn is_replay(
        &self,
        op: &OperationId,
        expected: &ContentKey,
        target: MonitorId,
    ) -> Result<bool, AppError> {
        let earlier = valid(self.revisions.find_by_op(op).await.map_err(read_error)?);
        if earlier.is_empty() {
            return Ok(false);
        }
        if earlier
            .iter()
            .all(|r| r.monitor_id == target && &r.content_key() == expected)
        {
            Ok(true)
        } else {
            Err(AppError::IdempotencyKeyReused)
        }
    }

    pub async fn get(&self, id: MonitorId) -> Result<MonitorView, AppError> {
        let view = self.load(id).await?.ok_or(AppError::NotFound)?;
        if view.head.is_tombstone() {
            return Err(AppError::Deleted {
                revision: view.head.revision_id,
            });
        }
        Ok(view)
    }

    /// Live labels for the monitors a view references. Apply the same validation,
    /// conflict resolution, tombstone and unsupported-version rules as the monitor list.
    pub(crate) async fn names_for(
        &self,
        ids: &[MonitorId],
    ) -> Result<HashMap<MonitorId, Option<String>>, AppError> {
        let identities: Vec<_> = self
            .monitors
            .identities_for(ids)
            .await
            .map_err(read_error)?
            .into_iter()
            .filter_map(Result::ok)
            .collect();
        let mut revisions = self.revisions_by_monitor(&identities).await?;
        let mut names = HashMap::new();
        for identity in identities {
            let id = identity.monitor_id;
            if let Some(view) = view_of(identity, &revisions.remove(&id).unwrap_or_default())
                && !view.head.is_tombstone()
            {
                names.insert(id, view.head.spec().map(|s| s.name.clone()));
            }
        }
        Ok(names)
    }

    /// When a monitor was created: its identity's time, which a deletion does not remove (the
    /// identity row stays). One read. `None` when the identity is unknown here, or does not
    /// validate (the store counted it).
    pub async fn created_at(&self, id: MonitorId) -> Result<Option<TimestampMs>, AppError> {
        Ok(
            match self.monitors.get_identity(id).await.map_err(read_error)? {
                Some(Ok(identity)) => Some(identity.created_at),
                _ => None,
            },
        )
    }

    /// Create a monitor. Returns whether this call created it (`false` for a keyed replay).
    pub async fn create(
        &self,
        ctx: RequestContext,
        spec: MonitorSpec,
    ) -> Result<(MonitorView, bool), AppError> {
        validate_spec(&spec).map_err(AppError::Validation)?;
        let hash = spec_hash(&canonical_json(&spec));
        let op = op_id(&ctx);
        let _op_guard = self.op_lock(op.as_ref()).await;
        let monitor_id = match (&op, keyed_monitor_id(&ctx)) {
            (Some(op), Some(keyed)) => {
                if self
                    .is_replay(op, &ContentKey::Spec(hash.clone()), keyed)
                    .await?
                {
                    return Ok((self.get(keyed).await?, false));
                }
                // The original revision may have been compacted away; the identity row stays.
                if self
                    .monitors
                    .get_identity(keyed)
                    .await
                    .map_err(read_error)?
                    .is_some()
                {
                    return Ok((self.get(keyed).await?, false));
                }
                keyed
            }
            _ => self.ids.monitor_id(),
        };
        let now = self.clock.now();
        let revision = MonitorRevision {
            revision_id: self.ids.revision_id(),
            monitor_id,
            parent: None,
            clock: clock_after(None, now)?,
            kind: RevisionKind::Create,
            body: RevisionBody::Spec {
                spec: Box::new(spec),
                spec_hash: hash,
            },
            author: Author {
                node_id: ctx.node_id,
                principal: ctx.principal,
            },
            op_id: op.clone(),
            created_at: now,
        };
        let identity = MonitorIdentity {
            monitor_id,
            created_at: now,
            created_by: ctx.node_id,
            created_op: op,
        };
        self.monitors
            .create(&identity, &revision)
            .await
            .map_err(|e| write_error(e, monitor_id))?;
        Ok((self.get(monitor_id).await?, true))
    }

    /// The current head, provided the monitor exists, is not deleted, is not managed by a
    /// newer build, and matches `if_match`.
    async fn writable_head(
        &self,
        id: MonitorId,
        if_match: Option<RevisionId>,
    ) -> Result<MonitorView, AppError> {
        let view = self.load(id).await?.ok_or(AppError::NotFound)?;
        if view.head.is_tombstone() {
            return Err(AppError::Deleted {
                revision: view.head.revision_id,
            });
        }
        if let Some(expected) = if_match
            && expected != view.head.revision_id
        {
            return Err(AppError::PreconditionFailed {
                current: view.head.revision_id,
            });
        }
        if let RevisionBody::Unsupported { spec_version, .. } = view.head.body {
            return Err(AppError::Unsupported { spec_version });
        }
        Ok(view)
    }

    /// Replace the monitor's spec (PUT). Writing the head's own spec again is a no-op unless
    /// there are conflicts, which a new child of the head resolves.
    pub async fn update(
        &self,
        ctx: RequestContext,
        id: MonitorId,
        spec: MonitorSpec,
        if_match: Option<RevisionId>,
    ) -> Result<MonitorView, AppError> {
        validate_spec(&spec).map_err(AppError::Validation)?;
        let hash = spec_hash(&canonical_json(&spec));
        let op = op_id(&ctx);
        let _op_guard = self.op_lock(op.as_ref()).await;
        let _guard = self.monitor_lock(id).await;
        if let Some(op) = &op
            && self
                .is_replay(op, &ContentKey::Spec(hash.clone()), id)
                .await?
        {
            return self.get(id).await;
        }
        let view = self.writable_head(id, if_match).await?;
        if view.conflicts.is_empty() && view.head.content_key() == ContentKey::Spec(hash.clone()) {
            return Ok(view);
        }
        let now = self.clock.now();
        let revision = MonitorRevision {
            revision_id: self.ids.revision_id(),
            monitor_id: id,
            parent: Some(view.head.revision_id),
            clock: clock_after(Some(view.head.clock), now)?,
            kind: RevisionKind::Update,
            body: RevisionBody::Spec {
                spec: Box::new(spec),
                spec_hash: hash,
            },
            author: Author {
                node_id: ctx.node_id,
                principal: ctx.principal,
            },
            op_id: op,
            created_at: now,
        };
        self.revisions
            .append(&revision)
            .await
            .map_err(|e| write_error(e, id))?;
        self.get(id).await
    }

    /// Delete the monitor (a tombstone revision). Deleting a deleted monitor succeeds.
    pub async fn delete(
        &self,
        ctx: RequestContext,
        id: MonitorId,
        if_match: Option<RevisionId>,
    ) -> Result<(), AppError> {
        let op = op_id(&ctx);
        let _op_guard = self.op_lock(op.as_ref()).await;
        let _guard = self.monitor_lock(id).await;
        if let Some(op) = &op
            && self.is_replay(op, &ContentKey::Tombstone, id).await?
        {
            return Ok(());
        }
        let view = match self.writable_head(id, if_match).await {
            Err(AppError::Deleted { .. }) => return Ok(()),
            other => other?,
        };
        let now = self.clock.now();
        let tombstone = MonitorRevision {
            revision_id: self.ids.revision_id(),
            monitor_id: id,
            parent: Some(view.head.revision_id),
            clock: clock_after(Some(view.head.clock), now)?,
            kind: RevisionKind::Delete,
            body: RevisionBody::Tombstone,
            author: Author {
                node_id: ctx.node_id,
                principal: ctx.principal,
            },
            op_id: op,
            created_at: now,
        };
        self.revisions
            .append(&tombstone)
            .await
            .map_err(|e| write_error(e, id))?;
        Ok(())
    }

    /// Live monitors in `monitor_id` order after `after` (a raw key from a previous call),
    /// filtered. Returns at most `limit` views and the cursor to continue from: `None` once no
    /// further monitor matches. Rows that fail validation are skipped without ending the
    /// listing. A filter that matches few monitors may return a short page with a cursor after
    /// scanning `MAX_LIST_SCAN_PAGES` pages of identities.
    pub async fn list(
        &self,
        after: Option<String>,
        limit: u32,
        filter: MonitorFilter,
    ) -> Result<(Vec<MonitorView>, Option<String>), AppError> {
        let limit = limit.max(1);
        let mut out: Vec<MonitorView> = Vec::new();
        let mut cursor = after;
        for _ in 0..MAX_LIST_SCAN_PAGES {
            let KeysetPage { rows, last_key } = self
                .monitors
                .list_identities(cursor.clone(), limit)
                .await
                .map_err(read_error)?;
            // A short page is the last one, whatever its rows turned out to be.
            let exhausted = rows.len() < limit as usize;
            let identities: Vec<MonitorIdentity> =
                rows.into_iter().filter_map(Result::ok).collect();
            let mut by_monitor = self.revisions_by_monitor(&identities).await?;
            for identity in identities {
                let revisions = by_monitor.remove(&identity.monitor_id).unwrap_or_default();
                let Some(view) = view_of(identity, &revisions) else {
                    continue;
                };
                if view.head.is_tombstone() || !filter.matches(&view.head) {
                    continue;
                }
                if out.len() == limit as usize {
                    // One more match exists: the page is full and the listing continues
                    // after its last item.
                    let last = out.last().map(|v| v.identity.monitor_id.to_string());
                    return Ok((out, last));
                }
                out.push(view);
            }
            if exhausted {
                return Ok((out, None));
            }
            cursor = last_key;
        }
        Ok((out, cursor))
    }

    async fn revisions_by_monitor(
        &self,
        identities: &[MonitorIdentity],
    ) -> Result<HashMap<MonitorId, Vec<MonitorRevision>>, AppError> {
        let ids: Vec<MonitorId> = identities.iter().map(|i| i.monitor_id).collect();
        let mut by_monitor: HashMap<MonitorId, Vec<MonitorRevision>> = HashMap::new();
        if !ids.is_empty() {
            for r in valid(
                self.revisions
                    .revisions_for(&ids)
                    .await
                    .map_err(read_error)?,
            ) {
                by_monitor.entry(r.monitor_id).or_default().push(r);
            }
        }
        Ok(by_monitor)
    }

    /// Revisions newest first, strictly before `before` (a raw key from a previous call), and
    /// the cursor for the next page. Rows that fail validation are skipped without ending it.
    pub async fn history(
        &self,
        id: MonitorId,
        before: Option<HistoryKey>,
        limit: u32,
    ) -> Result<(Vec<MonitorRevision>, Option<HistoryKey>), AppError> {
        let limit = limit.max(1);
        if !matches!(
            self.monitors.get_identity(id).await.map_err(read_error)?,
            Some(Ok(_))
        ) {
            return Err(AppError::NotFound);
        }
        let KeysetPage { rows, last_key } = self
            .revisions
            .history(id, before, limit)
            .await
            .map_err(read_error)?;
        let next = if rows.len() == limit as usize {
            last_key
        } else {
            None
        };
        Ok((valid(rows), next))
    }

    /// One compaction pass, resuming where the previous one stopped: for each monitor, delete
    /// the old ancestors `plan_compaction` selects, oldest first, up to `budget` revisions.
    /// Returns how many were deleted.
    pub async fn compact_once(
        &self,
        policy: &CompactionPolicy,
        budget: usize,
    ) -> Result<u64, AppError> {
        let mut resume = self.compaction_cursor.lock().await;
        let now = self.clock.now();
        let mut remaining = budget;
        let mut deleted = 0u64;
        let mut cursor = resume.clone();
        loop {
            let KeysetPage { rows, last_key } = self
                .monitors
                .list_identities(cursor.clone(), COMPACTION_PAGE)
                .await
                .map_err(read_error)?;
            let exhausted = rows.len() < COMPACTION_PAGE as usize;
            let identities: Vec<MonitorIdentity> =
                rows.into_iter().filter_map(Result::ok).collect();
            let mut by_monitor = self.revisions_by_monitor(&identities).await?;
            for identity in &identities {
                let id = identity.monitor_id;
                let before_this = cursor.clone();
                cursor = Some(id.to_string());
                let revisions = by_monitor.remove(&id).unwrap_or_default();
                let mut plan = plan_for(&revisions, now, policy);
                if plan.is_empty() {
                    continue;
                }
                let partial = plan.len() > remaining;
                plan.truncate(remaining);
                let n = self
                    .revisions
                    .delete(&plan)
                    .await
                    .map_err(|e| write_error(e, id))?;
                metrics::counter!(REVISIONS_COMPACTED_TOTAL).increment(n);
                deleted += n;
                remaining -= plan.len();
                if remaining == 0 {
                    // Revisit a monitor whose plan did not fit.
                    *resume = if partial { before_this } else { cursor };
                    return Ok(deleted);
                }
            }
            if exhausted {
                *resume = None; // a full pass is done; the next run starts over
                return Ok(deleted);
            }
            cursor = last_key;
        }
    }
}

/// Revisions of one monitor that compaction may delete now, oldest first.
fn plan_for(
    revisions: &[MonitorRevision],
    now: TimestampMs,
    policy: &CompactionPolicy,
) -> Vec<RevisionId> {
    let leaves = leaves_of(revisions);
    let Some(head) = select_head(&leaves).map(|h| h.head.revision_id) else {
        return Vec::new();
    };
    let leaf_ids: HashSet<RevisionId> = leaves.iter().map(|l| l.revision.revision_id).collect();
    let metas: Vec<RevisionMeta> = revisions
        .iter()
        .map(|r| RevisionMeta {
            revision_id: r.revision_id,
            parent: r.parent,
            clock: r.clock,
            created_at: r.created_at,
        })
        .collect();
    plan_compaction(&metas, head, &leaf_ids, now, policy)
}
