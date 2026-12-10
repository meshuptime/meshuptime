-- An incident's changes as append-only events (detected, confirmed, updates, resolution,
-- merge, maintenance windows). Each row is written once; the state is folded in Rust.
CREATE TABLE incident_events (
    event_id TEXT NOT NULL PRIMARY KEY,
    incident_id TEXT NOT NULL DEFAULT '',
    clock_ms INTEGER NOT NULL DEFAULT 0,
    kind TEXT NOT NULL DEFAULT '',
    value TEXT NOT NULL DEFAULT '',
    author_node TEXT NOT NULL DEFAULT '',
    author_principal TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX incident_events_by_incident ON incident_events (incident_id, clock_ms, event_id);
-- The projection's tail read: events created since a moment.
CREATE INDEX incident_events_by_time ON incident_events (created_at_ms, event_id);
