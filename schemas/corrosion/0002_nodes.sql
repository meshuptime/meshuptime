-- Application-owned membership (ADR-0007). Each row is written only by the node it describes.

-- Self-description; fully rewritten at startup and every N heartbeats.
CREATE TABLE nodes (
    node_id TEXT NOT NULL PRIMARY KEY,
    name TEXT NOT NULL DEFAULT '',
    region TEXT NOT NULL DEFAULT '',
    deployment_id TEXT NOT NULL DEFAULT '',
    app_version TEXT NOT NULL DEFAULT '',
    schema_version INTEGER NOT NULL DEFAULT 0,
    corrosion_actor_id TEXT NOT NULL DEFAULT '',
    roles_json TEXT NOT NULL DEFAULT '[]',
    capabilities_json TEXT NOT NULL DEFAULT '[]',
    capacity INTEGER NOT NULL DEFAULT 0,
    labels_json TEXT NOT NULL DEFAULT '{}',
    geo_lat REAL,
    geo_lon REAL,
    registered_at_ms INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL DEFAULT 0
);

-- Liveness signal; guarded upsert so a late in-flight write never regresses it.
CREATE TABLE node_heartbeats (
    node_id TEXT NOT NULL PRIMARY KEY,
    boot_id TEXT NOT NULL DEFAULT '',
    seq INTEGER NOT NULL DEFAULT 0,
    sent_at_ms INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL DEFAULT '',
    ready INTEGER NOT NULL DEFAULT 0
);
