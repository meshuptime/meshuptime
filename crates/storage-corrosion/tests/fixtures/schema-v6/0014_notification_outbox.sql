-- Outbox definition shipped with schema 6, before announcement notifications.
CREATE TABLE notification_outbox (
    notification_id TEXT NOT NULL PRIMARY KEY,
    channel_id TEXT NOT NULL DEFAULT '',
    source_kind TEXT NOT NULL DEFAULT '',
    incident_id TEXT NOT NULL DEFAULT '',
    event_id TEXT NOT NULL DEFAULT '',
    request_id TEXT NOT NULL DEFAULT '',
    notify_on TEXT NOT NULL DEFAULT '',
    monitor_ids TEXT NOT NULL DEFAULT '[]',
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    created_by_node TEXT NOT NULL DEFAULT '',
    payload TEXT NOT NULL DEFAULT ''
);

CREATE INDEX notification_outbox_by_time ON notification_outbox (created_at_ms, notification_id);
CREATE INDEX notification_outbox_by_channel ON notification_outbox (channel_id, created_at_ms);
