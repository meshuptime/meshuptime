-- Marks on credentials (schema 8), kept apart from `credentials` so that credential writes
-- carry no column a schema 7 node lacks. Credential reads LEFT JOIN this table.
-- revoked_at_ms: a bootstrap credential's revocation (NULL = live). On one node a later
-- revoke keeps the first timestamp; concurrent revokes on two nodes converge on the larger.
-- The tombstone is this mark row: a row that records a revocation is never deleted.
-- retires_credential_id: set on a setup enrollment, the bootstrap credential its completion
-- revokes ('' = none). This row may go with its enrollment (enrollment ids are never reused).
CREATE TABLE credential_marks (
    credential_id TEXT NOT NULL PRIMARY KEY,
    revoked_at_ms INTEGER,
    retires_credential_id TEXT NOT NULL DEFAULT ''
);
