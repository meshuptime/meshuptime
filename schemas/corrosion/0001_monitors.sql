-- Monitor identity and immutable configuration revisions (docs/architecture/data-model.md).
-- Corrosion rules: CREATE TABLE / CREATE INDEX only; non-null primary keys; NOT NULL columns
-- need a DEFAULT; no UNIQUE, REFERENCES or CHECK; additive changes only; column definitions
-- never change once shipped.

-- One row per monitor ever created; never deleted. Written with ON CONFLICT DO NOTHING.
CREATE TABLE monitors (
    monitor_id TEXT NOT NULL PRIMARY KEY,
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    created_by_node TEXT NOT NULL DEFAULT '',
    created_op_id TEXT NOT NULL DEFAULT ''
);

-- Immutable revisions; each row is written once by exactly one node (ADR-0004/0005).
CREATE TABLE monitor_revisions (
    revision_id TEXT NOT NULL PRIMARY KEY,
    monitor_id TEXT NOT NULL DEFAULT '',
    parent_revision_id TEXT NOT NULL DEFAULT '',
    clock_ms INTEGER NOT NULL DEFAULT 0,
    kind TEXT NOT NULL DEFAULT '',
    spec_version INTEGER NOT NULL DEFAULT 0,
    spec_json TEXT NOT NULL DEFAULT '',
    spec_hash TEXT NOT NULL DEFAULT '',
    name TEXT NOT NULL DEFAULT '',
    monitor_type TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 0,
    author_node_id TEXT NOT NULL DEFAULT '',
    author_principal TEXT NOT NULL DEFAULT '',
    op_id TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX monitor_revisions_by_monitor ON monitor_revisions (monitor_id, clock_ms, revision_id);
CREATE INDEX monitor_revisions_by_parent ON monitor_revisions (parent_revision_id);
CREATE INDEX monitor_revisions_by_op ON monitor_revisions (op_id);
