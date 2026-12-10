-- Sessions, API tokens and enrollment tokens. Only SHA-256 hashes of the token strings are
-- stored, never plaintext. Written once; revoke, logout, consumption and expiry compaction
-- delete the row (ids are random and never reused).
CREATE TABLE credentials (
    credential_id TEXT NOT NULL PRIMARY KEY,
    user_id TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL DEFAULT '',
    name TEXT NOT NULL DEFAULT '',
    secret_hash TEXT NOT NULL DEFAULT '',
    scopes TEXT NOT NULL DEFAULT '[]',
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    expires_at_ms INTEGER,
    created_by_node TEXT NOT NULL DEFAULT '',
    created_by_principal TEXT NOT NULL DEFAULT ''
);

CREATE INDEX credentials_by_user ON credentials (user_id, kind, credential_id);
CREATE INDEX credentials_by_expiry ON credentials (expires_at_ms);
