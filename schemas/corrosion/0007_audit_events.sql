-- Administrative audit log: append-only, written in the same transaction as the change it
-- records, deleted by retention compaction. Details never contain secrets or personal data.
CREATE TABLE audit_events (
    event_id TEXT NOT NULL PRIMARY KEY,
    occurred_at_ms INTEGER NOT NULL DEFAULT 0,
    node_id TEXT NOT NULL DEFAULT '',
    actor TEXT NOT NULL DEFAULT '',
    action_name TEXT NOT NULL DEFAULT '',
    target_kind TEXT NOT NULL DEFAULT '',
    target_id TEXT NOT NULL DEFAULT '',
    details TEXT NOT NULL DEFAULT '{}',
    request_id TEXT NOT NULL DEFAULT ''
);

CREATE INDEX audit_by_time ON audit_events (occurred_at_ms, event_id);
