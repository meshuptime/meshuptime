//! The generic core of config documents (design D8): keyed and unkeyed create, get, the live
//! set, replace with `If-Match`, delete, and a document's events, for any document type whose
//! JSON has a canonical form ([`DocSpec`]).
//!
//! Documents are read through their heads (`config_doc_head(s)`), never through their whole
//! history, and always through their own type: an id of another type's document is 404 to
//! every operation, so a route for one type can never read or write another's documents.
//!
//! Every write of a type holds one per-type lock on this node while it reads the live set,
//! runs the caller's `check` (uniqueness and caps) and writes, so two requests on one node
//! cannot both pass the check. The lock belongs to the store and the type, not to the
//! `ConfigDocs` value: however many are built over one store, they share it. Two nodes can
//! both pass (a partition): what that leaves is the domain's business (status pages:
//! `Claims`).
//!
//! A keyed create derives the document id and its first event's id from the
//! `Idempotency-Key`, as `ChannelService` does: a replay, on any node the first write reached,
//! finds the first event and returns the document as it is now, before any check (a replay
//! is not a new document); a retry on another node before that writes the same rows. An id
//! derived from a key that another type's document already holds is refused, not appended to.

use crate::errors::{read_error, write_error};
use crate::idempotency::{keyed_config_doc_event_id, keyed_config_doc_id, op_id};
use crate::locks::KeyedLocks;
use crate::ports::{Clock, IdGenerator};
use crate::{AppError, RequestContext};
use meshuptime_domain::config_doc::{ConfigDocEvent, ConfigDocIdentity, DocChange, DocType};
use meshuptime_domain::ids::{ConfigDocEventId, ConfigDocId};
use meshuptime_domain::monitor::{Author, SpecViolations};
use meshuptime_domain::time::{RevisionClock, TimestampMs, next_clock};
use meshuptime_observability::names::REPLICATED_ROWS_INVALID_TOTAL;
use meshuptime_storage::{AlertingState, AlertingWrite, DocHead, StorageError, pack_alerting};
use std::marker::PhantomData;
use std::sync::{Arc, LazyLock};
use tokio::sync::OwnedMutexGuard;

/// A document type's JSON: its canonical form, and the parser that accepts only that form.
pub trait DocSpec: Clone + Send + Sync + 'static {
    const DOC_TYPE: DocType;
    /// The one byte sequence stored for this value; every violation when it is invalid.
    fn canonical_json(&self) -> Result<String, SpecViolations>;
    /// Accepts only what `canonical_json` produces.
    fn parse_canonical(json: &str) -> Result<Self, String>;
}

/// A live document: its identity, the event that set this version (its ETag), when and at
/// what clock, the size of its JSON, and the parsed value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveDoc<S> {
    pub identity: ConfigDocIdentity,
    pub etag: ConfigDocEventId,
    pub updated_at: TimestampMs,
    /// The clock of the event that set this version: where it sits in fold order.
    pub clock: RevisionClock,
    /// Bytes of the stored canonical JSON.
    pub json_len: usize,
    pub spec: S,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocCreated<S> {
    pub doc: LiveDoc<S>,
    /// False for a keyed replay.
    pub created: bool,
}

/// The write locks of every store and type in this process. An entry lives while a write
/// holds or awaits it, and a write's `ConfigDocs` keeps its store alive, so a key (the
/// store's address and the type) never names two stores at once.
static WRITE_LOCKS: LazyLock<KeyedLocks> = LazyLock::new(KeyedLocks::new);

pub struct ConfigDocs<S> {
    store: Arc<dyn AlertingState>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
    spec: PhantomData<fn() -> S>,
}

/// A head's live document, or `None` when it is deleted, has no `set`, or does not parse (the
/// last counted and logged: every node skips it alike).
fn live_doc<S: DocSpec>(head: DocHead) -> Option<LiveDoc<S>> {
    if head.deleted {
        return None;
    }
    let event = head.head?;
    let DocChange::Set(json) = &event.change else {
        return None;
    };
    match S::parse_canonical(json) {
        Ok(spec) => Some(LiveDoc {
            json_len: json.len(),
            identity: head.identity,
            etag: event.event_id,
            updated_at: event.created_at,
            clock: event.clock,
            spec,
        }),
        Err(error) => {
            tracing::warn!(doc = %head.identity.doc_id, doc_type = S::DOC_TYPE.as_str(), %error, "skipping a config document that does not parse");
            metrics::counter!(REPLICATED_ROWS_INVALID_TOTAL, "table" => "config_doc_events")
                .increment(1);
            None
        }
    }
}

impl<S: DocSpec> ConfigDocs<S> {
    pub fn new(
        store: Arc<dyn AlertingState>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> ConfigDocs<S> {
        ConfigDocs {
            store,
            clock,
            ids,
            spec: PhantomData,
        }
    }

    /// Held by every write of this type to this store, around its check and its write.
    async fn write_lock(&self) -> OwnedMutexGuard<()> {
        let key = format!(
            "{:p}/{}",
            Arc::as_ptr(&self.store).cast::<()>(),
            S::DOC_TYPE.as_str()
        );
        WRITE_LOCKS.lock(&key).await
    }

    /// Whether a document of another type already has `id`, deleted or not. A document id
    /// belongs to one type for good.
    async fn held_by_another_type(&self, id: ConfigDocId) -> Result<bool, AppError> {
        for doc_type in DocType::ALL {
            if doc_type != S::DOC_TYPE
                && self
                    .store
                    .config_doc_head(doc_type, id)
                    .await
                    .map_err(read_error)?
                    .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The document's head, if it is of this type. A row that fails validation is unknown
    /// (the store counted it).
    async fn head(&self, id: ConfigDocId) -> Result<Option<DocHead>, AppError> {
        match self
            .store
            .config_doc_head(S::DOC_TYPE, id)
            .await
            .map_err(read_error)?
        {
            Some(Ok(head)) => Ok(Some(head)),
            Some(Err(bad)) => {
                tracing::warn!(table = bad.table, key = %bad.key, reason = %bad.reason, "an unreadable config document");
                Ok(None)
            }
            None => Ok(None),
        }
    }

    pub async fn get(&self, id: ConfigDocId) -> Result<LiveDoc<S>, AppError> {
        self.head(id)
            .await?
            .and_then(live_doc)
            .ok_or(AppError::NotFound)
    }

    /// Every live document of this type, by id. Unreadable ones are skipped (and counted).
    pub async fn live(&self) -> Result<Vec<LiveDoc<S>>, AppError> {
        let heads = self
            .store
            .config_doc_heads(S::DOC_TYPE)
            .await
            .map_err(read_error)?;
        Ok(heads
            .into_iter()
            .filter_map(|row| match row {
                Ok(head) => live_doc(head),
                Err(bad) => {
                    tracing::warn!(table = bad.table, key = %bad.key, reason = %bad.reason, "skipping an unreadable config document");
                    None
                }
            })
            .collect())
    }

    /// Every event of a document of this type (deleted ones included), by clock and id.
    pub async fn events(&self, id: ConfigDocId) -> Result<Vec<ConfigDocEvent>, AppError> {
        if self.head(id).await?.is_none() {
            return Err(AppError::NotFound);
        }
        self.all_events(id).await
    }

    async fn all_events(&self, id: ConfigDocId) -> Result<Vec<ConfigDocEvent>, AppError> {
        Ok(self
            .store
            .config_doc_events(&[id])
            .await
            .map_err(read_error)?
            .into_iter()
            .filter_map(Result::ok)
            .collect())
    }

    /// Creates a document. A keyed replay returns the document as it is now, before `check`
    /// runs; otherwise `check(id, live)` runs against every live document of this type under
    /// the type's lock, and its error is the answer.
    pub async fn create<F>(
        &self,
        ctx: &RequestContext,
        spec: &S,
        check: F,
    ) -> Result<DocCreated<S>, AppError>
    where
        F: FnOnce(ConfigDocId, &[LiveDoc<S>]) -> Result<(), AppError> + Send,
    {
        let json = spec.canonical_json().map_err(AppError::Validation)?;
        let keyed = keyed_config_doc_id(ctx);
        let id = keyed.unwrap_or_else(|| self.ids.config_doc_id());
        let event_id = keyed_config_doc_event_id(ctx, id);
        let _guard = self.write_lock().await;
        let mut parent: Option<RevisionClock> = None;
        let mut identity: Option<ConfigDocIdentity> = None;
        if keyed.is_some() {
            // The key's material includes the route, so another type holding this id is
            // all but impossible; appending to its document would corrupt it, so the core
            // does not depend on that.
            if self.held_by_another_type(id).await? {
                return Err(AppError::IdempotencyKeyReused);
            }
            match self
                .store
                .config_doc_head(S::DOC_TYPE, id)
                .await
                .map_err(read_error)?
            {
                None => {}
                Some(Err(bad)) => {
                    return Err(AppError::Internal(format!(
                        "the keyed document {id} is unreadable: {}",
                        bad.reason
                    )));
                }
                Some(Ok(head)) => {
                    // The same key, a different request.
                    if head.identity.created_op != op_id(ctx) {
                        return Err(AppError::IdempotencyKeyReused);
                    }
                    let events = self.all_events(id).await?;
                    let first = event_id.and_then(|k| events.iter().find(|e| e.event_id == k));
                    if let Some(first) = first {
                        if first.change != DocChange::Set(json) {
                            return Err(AppError::IdempotencyKeyReused);
                        }
                        let doc = live_doc(head).ok_or(AppError::NotFound)?;
                        return Ok(DocCreated {
                            doc,
                            created: false,
                        });
                    }
                    if head.deleted {
                        return Err(AppError::NotFound);
                    }
                    // The identity arrived without its first event: write the event, after
                    // every event already stored.
                    parent = events.iter().map(|e| e.clock).max();
                    identity = Some(head.identity);
                }
            }
        }
        let live = self.live().await?;
        check(id, &live)?;
        let now = self.clock.now();
        let mut writes = Vec::new();
        let identity = match identity {
            Some(identity) => identity,
            None => {
                let identity = ConfigDocIdentity {
                    doc_id: id,
                    doc_type: S::DOC_TYPE,
                    created_at: now,
                    created_by_node: ctx.node_id,
                    created_by: ctx.principal.clone(),
                    created_op: op_id(ctx),
                };
                writes.push(AlertingWrite::InsertDoc(identity.clone()));
                identity
            }
        };
        let event = self.event(ctx, id, parent, event_id, DocChange::Set(json.clone()), now)?;
        writes.push(AlertingWrite::InsertDocEvent(event.clone()));
        self.write(writes, id).await?;
        Ok(DocCreated {
            doc: LiveDoc {
                identity,
                etag: event.event_id,
                updated_at: event.created_at,
                clock: event.clock,
                json_len: json.len(),
                spec: spec.clone(),
            },
            created: true,
        })
    }

    /// Replaces a document of this type; `if_match` is the ETag the caller last saw. `check`
    /// runs as for [`ConfigDocs::create`], with the document's own id.
    pub async fn replace<F>(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
        spec: &S,
        if_match: Option<ConfigDocEventId>,
        check: F,
    ) -> Result<LiveDoc<S>, AppError>
    where
        F: FnOnce(ConfigDocId, &[LiveDoc<S>]) -> Result<(), AppError> + Send,
    {
        self.replace_checked(ctx, id, spec, if_match, Some(check))
            .await
    }

    /// A single-document replacement with no cross-document uniqueness check.
    pub(crate) async fn replace_one(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
        spec: &S,
        if_match: Option<ConfigDocEventId>,
    ) -> Result<LiveDoc<S>, AppError> {
        type Check<S> = fn(ConfigDocId, &[LiveDoc<S>]) -> Result<(), AppError>;
        self.replace_checked(ctx, id, spec, if_match, None::<Check<S>>)
            .await
    }

    async fn replace_checked<F>(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
        spec: &S,
        if_match: Option<ConfigDocEventId>,
        check: Option<F>,
    ) -> Result<LiveDoc<S>, AppError>
    where
        F: FnOnce(ConfigDocId, &[LiveDoc<S>]) -> Result<(), AppError> + Send,
    {
        let json = spec.canonical_json().map_err(AppError::Validation)?;
        let _guard = self.write_lock().await;
        let (identity, head) = self.writable(id, if_match).await?;
        if let Some(check) = check {
            check(id, &self.live().await?)?;
        }
        let event = self.event(
            ctx,
            id,
            Some(head.clock),
            None,
            DocChange::Set(json.clone()),
            self.clock.now(),
        )?;
        self.write(vec![AlertingWrite::InsertDocEvent(event.clone())], id)
            .await?;
        Ok(LiveDoc {
            identity,
            etag: event.event_id,
            updated_at: event.created_at,
            clock: event.clock,
            json_len: json.len(),
            spec: spec.clone(),
        })
    }

    /// Deletes a document of this type for good (its id is never reused).
    pub async fn delete(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
        if_match: Option<ConfigDocEventId>,
    ) -> Result<(), AppError> {
        let _guard = self.write_lock().await;
        let (_, head) = self.writable(id, if_match).await?;
        let event = self.event(
            ctx,
            id,
            Some(head.clock),
            None,
            DocChange::Deleted,
            self.clock.now(),
        )?;
        self.write(vec![AlertingWrite::InsertDocEvent(event)], id)
            .await
            .map(|_| ())
    }

    /// The identity and head of a document of this type that is not deleted, provided
    /// `if_match` (when given) is its ETag. A head that no longer parses can still be replaced
    /// or deleted.
    async fn writable(
        &self,
        id: ConfigDocId,
        if_match: Option<ConfigDocEventId>,
    ) -> Result<(ConfigDocIdentity, ConfigDocEvent), AppError> {
        let head = self.head(id).await?.ok_or(AppError::NotFound)?;
        let (false, Some(event)) = (head.deleted, head.head) else {
            return Err(AppError::NotFound);
        };
        if let Some(expected) = if_match
            && expected != event.event_id
        {
            return Err(AppError::EtagMismatch {
                current: event.event_id.to_string(),
            });
        }
        Ok((head.identity, event))
    }

    /// A new event whose clock follows `parent` (the latest known); `event_id` when given (a
    /// keyed create's first `set`), else a fresh id.
    fn event(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
        parent: Option<RevisionClock>,
        event_id: Option<ConfigDocEventId>,
        change: DocChange,
        now: TimestampMs,
    ) -> Result<ConfigDocEvent, AppError> {
        Ok(ConfigDocEvent {
            event_id: event_id.unwrap_or_else(|| self.ids.config_doc_event_id()),
            doc_id: id,
            clock: next_clock(parent, now)
                .map_err(|e| AppError::Internal(format!("config document clock: {e}")))?,
            change,
            author: Author {
                node_id: ctx.node_id,
                principal: ctx.principal.clone(),
            },
            created_at: now,
        })
    }

    /// Packing's rejection would be a document over its budget, which `canonical_json` already
    /// refused; the store's own errors may carry SQL and go through `write_error`.
    async fn write(&self, writes: Vec<AlertingWrite>, id: ConfigDocId) -> Result<(), AppError> {
        let batches = pack_alerting(writes).map_err(|e| match e {
            StorageError::Rejected(m) => AppError::Internal(format!("config document {id}: {m}")),
            other => write_error(other, id),
        })?;
        for batch in batches {
            self.store
                .apply_alerting(&batch)
                .await
                .map_err(|e| write_error(e, id))?;
        }
        Ok(())
    }
}
