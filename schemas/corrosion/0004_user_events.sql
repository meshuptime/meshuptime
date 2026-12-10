-- A user's mutable state as append-only events (role, status, profile, credential cutoffs).
-- Each row is written once by one node; the current state is reduced per field in Rust.
-- Profile events are deleted when the user is deleted (personal data is erased).
CREATE TABLE user_events (
    event_id TEXT NOT NULL PRIMARY KEY,
    user_id TEXT NOT NULL DEFAULT '',
    clock_ms INTEGER NOT NULL DEFAULT 0,
    kind TEXT NOT NULL DEFAULT '',
    value TEXT NOT NULL DEFAULT '',
    author_node TEXT NOT NULL DEFAULT '',
    author_principal TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX user_events_by_user ON user_events (user_id, clock_ms, event_id);
