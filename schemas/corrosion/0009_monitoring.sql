-- Monitoring state (the monitoring engine, ADR-0018). Bounded: one row per (monitor, probe
-- node) plus a token per heartbeat rotation; raw check history stays node-local (ADR-0003).
-- Every row has one writer: a probe node its verdicts, a receiving node its pings, the
-- issuing node a token (insert-only).

-- One probe node's verdict on one monitor (state_id = monitor_id:node_id).
CREATE TABLE probe_states (
    state_id TEXT NOT NULL PRIMARY KEY,
    monitor_id TEXT NOT NULL DEFAULT '',
    node_id TEXT NOT NULL DEFAULT '',
    region TEXT NOT NULL DEFAULT '',
    revision_id TEXT NOT NULL DEFAULT '',
    verdict TEXT NOT NULL DEFAULT '',
    observed_at_ms INTEGER NOT NULL DEFAULT 0,
    consecutive INTEGER NOT NULL DEFAULT 0,
    latency_ms INTEGER,
    message TEXT NOT NULL DEFAULT '',
    fingerprint TEXT NOT NULL DEFAULT '',
    -- Schema 6: the failure streak carried from node to node (rows from before have window 0).
    window_start_ms INTEGER NOT NULL DEFAULT 0,
    failures INTEGER NOT NULL DEFAULT 0,
    successes INTEGER NOT NULL DEFAULT 0,
    errors INTEGER NOT NULL DEFAULT 0,
    -- The tracker's target verdict ('' = none), distinct from the published verdict.
    target TEXT NOT NULL DEFAULT ''
);

CREATE INDEX probe_states_by_monitor ON probe_states (monitor_id, node_id);

-- Heartbeat ping tokens (SHA-256); the newest of a monitor is the valid one.
CREATE TABLE heartbeat_tokens (
    token_hash TEXT NOT NULL PRIMARY KEY,
    monitor_id TEXT NOT NULL DEFAULT '',
    issued_by TEXT NOT NULL DEFAULT '',
    issued_at_ms INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX heartbeat_tokens_by_monitor ON heartbeat_tokens (monitor_id, issued_at_ms);

-- The newest ping a node received for a monitor (ping_id = monitor_id:node_id).
CREATE TABLE heartbeat_pings (
    ping_id TEXT NOT NULL PRIMARY KEY,
    monitor_id TEXT NOT NULL DEFAULT '',
    node_id TEXT NOT NULL DEFAULT '',
    last_ping_at_ms INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX heartbeat_pings_by_monitor ON heartbeat_pings (monitor_id, node_id);
