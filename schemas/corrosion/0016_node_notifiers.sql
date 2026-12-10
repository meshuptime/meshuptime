-- What each node can deliver with: the secret refs it holds and whether it can send email.
-- One row per node, replaced by that node alone.
CREATE TABLE node_notifiers (
    node_id TEXT NOT NULL PRIMARY KEY,
    -- JSON array of ref names.
    refs TEXT NOT NULL DEFAULT '[]',
    email INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL DEFAULT 0
);
