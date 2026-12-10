//! `AlertingState` over Corrosion. A child of `store`, so it shares the store's private
//! helpers.

use super::{CorrosionStore, IDS_PER_QUERY, json_array, receipt, statement};
use crate::map::{
    attempt_from_row, attempt_params, config_doc_counts_from_row, config_doc_event_from_row,
    config_doc_event_params, config_doc_from_row, config_doc_head_from_row, config_doc_params,
    incident_event_from_row, incident_event_params, incident_from_row, incident_params,
    node_notifiers_from_row, node_notifiers_params, notification_from_row, notification_params,
};
use crate::sql;
use async_trait::async_trait;
use corrosion_client::Statement;
use meshuptime_domain::config_doc::{ConfigDocEvent, ConfigDocIdentity, DocType};
use meshuptime_domain::ids::{ConfigDocId, IncidentEventId, IncidentId, NotificationId};
use meshuptime_domain::incident::{IncidentEvent, IncidentIdentity};
use meshuptime_domain::notify::{Attempt, NodeNotifiers, Notification};
use meshuptime_storage::{
    AlertingState, AlertingWrite, DocCounts, DocHead, KeysetPage, Loaded, MAX_ALERTING_ROWS,
    StorageError, WriteReceipt, validate_alerting_batch,
};
use std::collections::BTreeSet;

fn alerting_statement(write: &AlertingWrite) -> Result<Statement, StorageError> {
    Ok(match write {
        AlertingWrite::InsertIncident(r) => statement(sql::INSERT_INCIDENT, incident_params(r)),
        AlertingWrite::InsertIncidentEvent(r) => {
            statement(sql::INSERT_INCIDENT_EVENT, incident_event_params(r))
        }
        AlertingWrite::InsertDoc(r) => statement(sql::INSERT_CONFIG_DOC, config_doc_params(r)),
        AlertingWrite::InsertDocEvent(r) => {
            statement(sql::INSERT_CONFIG_DOC_EVENT, config_doc_event_params(r))
        }
        AlertingWrite::InsertNotification(r) => {
            statement(sql::INSERT_NOTIFICATION, notification_params(r)?)
        }
        AlertingWrite::InsertAttempt(r) => {
            statement(sql::INSERT_NOTIFICATION_ATTEMPT, attempt_params(r))
        }
        AlertingWrite::PutNodeNotifiers(r) => {
            statement(sql::UPSERT_NODE_NOTIFIERS, node_notifiers_params(r))
        }
    })
}

impl CorrosionStore {
    /// Rows of `sql` for each chunk of `ids` (one JSON-array parameter per query).
    async fn loaded_for_ids<I: Ord + Clone + ToString, T>(
        &self,
        sql: &'static str,
        ids: &[I],
        map: fn(&corrosion_client::Row) -> Loaded<T>,
    ) -> Result<Vec<Loaded<T>>, StorageError> {
        let unique: Vec<I> = ids
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut out = Vec::new();
        for chunk in unique.chunks(IDS_PER_QUERY) {
            out.extend(self.loaded(sql, vec![json_array(chunk)], map).await?);
        }
        Ok(out)
    }
}

#[async_trait]
impl AlertingState for CorrosionStore {
    async fn apply_alerting(&self, writes: &[AlertingWrite]) -> Result<WriteReceipt, StorageError> {
        validate_alerting_batch(writes)?;
        if writes.is_empty() {
            return Ok(WriteReceipt::default());
        }
        let statements = writes
            .iter()
            .map(alerting_statement)
            .collect::<Result<Vec<_>, _>>()?;
        self.write(&statements).await.map(receipt)
    }

    async fn incident(
        &self,
        id: IncidentId,
    ) -> Result<Option<Loaded<IncidentIdentity>>, StorageError> {
        self.one(sql::GET_INCIDENT, id.to_string(), incident_from_row)
            .await
    }

    async fn incidents(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<IncidentIdentity, String>, StorageError> {
        self.text_page(
            sql::LIST_INCIDENTS,
            vec![],
            after,
            limit.min(MAX_ALERTING_ROWS),
            "incident_id",
            incident_from_row,
        )
        .await
    }

    async fn incident_events(
        &self,
        incidents: &[IncidentId],
    ) -> Result<Vec<Loaded<IncidentEvent>>, StorageError> {
        self.loaded_for_ids(sql::INCIDENT_EVENTS_FOR, incidents, incident_event_from_row)
            .await
    }

    async fn incident_events_since(
        &self,
        after: Option<(i64, IncidentEventId)>,
        limit: u32,
    ) -> Result<Vec<Loaded<IncidentEvent>>, StorageError> {
        let (at, id) = after.map_or((i64::MIN, String::new()), |(t, id)| (t, id.to_string()));
        self.loaded(
            sql::INCIDENT_EVENTS_SINCE,
            vec![
                at.into(),
                at.into(),
                id.into(),
                limit.min(MAX_ALERTING_ROWS).into(),
            ],
            incident_event_from_row,
        )
        .await
    }

    async fn config_docs(
        &self,
        doc_type: DocType,
    ) -> Result<Vec<Loaded<ConfigDocIdentity>>, StorageError> {
        self.loaded(
            sql::CONFIG_DOCS_BY_TYPE,
            vec![doc_type.as_str().into(), MAX_ALERTING_ROWS.into()],
            config_doc_from_row,
        )
        .await
    }

    async fn config_doc_events(
        &self,
        docs: &[ConfigDocId],
    ) -> Result<Vec<Loaded<ConfigDocEvent>>, StorageError> {
        self.loaded_for_ids(sql::CONFIG_DOC_EVENTS_FOR, docs, config_doc_event_from_row)
            .await
    }

    async fn config_doc_heads(
        &self,
        doc_type: DocType,
    ) -> Result<Vec<Loaded<DocHead>>, StorageError> {
        self.loaded(
            sql::CONFIG_DOC_HEADS,
            vec![doc_type.as_str().into(), MAX_ALERTING_ROWS.into()],
            config_doc_head_from_row,
        )
        .await
    }

    async fn config_doc_head(
        &self,
        doc_type: DocType,
        id: ConfigDocId,
    ) -> Result<Option<Loaded<DocHead>>, StorageError> {
        Ok(self
            .loaded(
                sql::CONFIG_DOC_HEAD,
                vec![doc_type.as_str().into(), id.to_string().into()],
                config_doc_head_from_row,
            )
            .await?
            .into_iter()
            .next())
    }

    async fn config_doc_counts(&self, doc_type: DocType) -> Result<DocCounts, StorageError> {
        let rows = self
            .rows(
                sql::CONFIG_DOC_COUNTS,
                vec![doc_type.as_str().into(), doc_type.as_str().into()],
            )
            .await?;
        let row = rows
            .first()
            .ok_or_else(|| StorageError::Internal("config_doc_counts returned no row".into()))?;
        config_doc_counts_from_row(row)
    }

    async fn notifications_since(
        &self,
        after: Option<(i64, NotificationId)>,
        limit: u32,
    ) -> Result<Vec<Loaded<Notification>>, StorageError> {
        let (at, id) = after.map_or((i64::MIN, String::new()), |(t, id)| {
            (t, id.as_str().to_string())
        });
        self.loaded(
            sql::NOTIFICATIONS_SINCE,
            vec![
                at.into(),
                at.into(),
                id.into(),
                limit.min(MAX_ALERTING_ROWS).into(),
            ],
            notification_from_row,
        )
        .await
    }

    async fn notifications_before(
        &self,
        before: Option<(i64, NotificationId)>,
        limit: u32,
    ) -> Result<Vec<Loaded<Notification>>, StorageError> {
        let limit = limit.min(MAX_ALERTING_ROWS);
        match before {
            Some((at, id)) => {
                self.loaded(
                    sql::NOTIFICATIONS_BEFORE,
                    vec![at.into(), id.as_str().to_string().into(), limit.into()],
                    notification_from_row,
                )
                .await
            }
            None => {
                self.loaded(
                    sql::NOTIFICATIONS_NEWEST,
                    vec![limit.into()],
                    notification_from_row,
                )
                .await
            }
        }
    }

    async fn notification(
        &self,
        id: &NotificationId,
    ) -> Result<Option<Loaded<Notification>>, StorageError> {
        self.one(
            sql::GET_NOTIFICATION,
            id.as_str().to_string(),
            notification_from_row,
        )
        .await
    }

    async fn attempts(&self, ids: &[NotificationId]) -> Result<Vec<Loaded<Attempt>>, StorageError> {
        self.loaded_for_ids(sql::NOTIFICATION_ATTEMPTS_FOR, ids, attempt_from_row)
            .await
    }

    async fn node_notifiers(&self) -> Result<Vec<Loaded<NodeNotifiers>>, StorageError> {
        self.loaded(
            sql::NODE_NOTIFIERS,
            vec![MAX_ALERTING_ROWS.into()],
            node_notifiers_from_row,
        )
        .await
    }
}
