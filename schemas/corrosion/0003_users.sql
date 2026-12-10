-- User identity (docs/architecture/data-model.md, ADR-0015). One row per user, written once at
-- creation with ON CONFLICT DO NOTHING and never deleted. The only later write is the
-- deletion scrub, which sets username to '' (every writer writes the same value, so
-- replicas converge). Mutable state lives in user_events.
CREATE TABLE users (
    user_id TEXT NOT NULL PRIMARY KEY,
    username TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    created_by_node TEXT NOT NULL DEFAULT '',
    created_by_principal TEXT NOT NULL DEFAULT '',
    created_op_id TEXT NOT NULL DEFAULT ''
);

-- Best-effort uniqueness checks and username lookups.
CREATE INDEX users_by_username ON users (username);
