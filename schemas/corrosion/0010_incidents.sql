-- Incident identity (docs/architecture/incidents.md). One row per incident, written once with
-- ON CONFLICT DO NOTHING and never deleted; every writer of the same incident writes the
-- same bytes. Everything that changes lives in incident_events.
CREATE TABLE incidents (
    incident_id TEXT NOT NULL PRIMARY KEY,
    kind TEXT NOT NULL DEFAULT '',
    -- The monitor an automatic incident watches; '' for manual and maintenance incidents.
    monitor_id TEXT NOT NULL DEFAULT '',
    opened_at_ms INTEGER NOT NULL DEFAULT 0,
    created_by_node TEXT NOT NULL DEFAULT '',
    created_by_principal TEXT NOT NULL DEFAULT '',
    created_op_id TEXT NOT NULL DEFAULT ''
);

CREATE INDEX incidents_by_monitor ON incidents (monitor_id, opened_at_ms, incident_id);
CREATE INDEX incidents_by_time ON incidents (opened_at_ms, incident_id);
