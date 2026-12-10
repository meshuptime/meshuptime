-- A config document's `set` and `deleted` events; the latest set wins and any deletion is
-- final. value is the document's canonical JSON ('{}' for a deletion).
CREATE TABLE config_doc_events (
    event_id TEXT NOT NULL PRIMARY KEY,
    doc_id TEXT NOT NULL DEFAULT '',
    clock_ms INTEGER NOT NULL DEFAULT 0,
    kind TEXT NOT NULL DEFAULT '',
    value TEXT NOT NULL DEFAULT '',
    author_node TEXT NOT NULL DEFAULT '',
    author_principal TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX config_doc_events_by_doc ON config_doc_events (doc_id, clock_ms, event_id);
