-- One rendered message for one channel. The id is derived from the source and the channel,
-- so every node that materializes it writes the same row (insert-only).
CREATE TABLE notification_outbox (
    notification_id TEXT NOT NULL PRIMARY KEY,
    channel_id TEXT NOT NULL DEFAULT '',
    -- 'incident' (incident_id and event_id set), 'test' (request_id set) or, from schema 7,
    -- 'announcement' (announcement_id and event_id set: the announcement and its publication
    -- event); the others are ''.
    source_kind TEXT NOT NULL DEFAULT '',
    incident_id TEXT NOT NULL DEFAULT '',
    event_id TEXT NOT NULL DEFAULT '',
    request_id TEXT NOT NULL DEFAULT '',
    notify_on TEXT NOT NULL DEFAULT '',
    -- JSON array of the monitor ids the message is about.
    monitor_ids TEXT NOT NULL DEFAULT '[]',
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    created_by_node TEXT NOT NULL DEFAULT '',
    -- The canonical JSON of the rendered message.
    payload TEXT NOT NULL DEFAULT '',
    -- Schema 7: the announcement an 'announcement' row is about; '' for every other kind.
    announcement_id TEXT NOT NULL DEFAULT ''
);

CREATE INDEX notification_outbox_by_time ON notification_outbox (created_at_ms, notification_id);
CREATE INDEX notification_outbox_by_channel ON notification_outbox (channel_id, created_at_ms);
