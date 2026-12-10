-- Mesh membership and credentials (ADR-0017). Each row has one writer: the authority that
-- enrolled a member or issued a certificate, the node that created an enrollment, the
-- authority that consumed it, the node describing its own endpoints. Revocations are
-- insert-only and permanent.

-- An enrolled member; written once by the authority that enrolled it.
CREATE TABLE mesh_members (
    node_id TEXT NOT NULL PRIMARY KEY,
    cluster_id TEXT NOT NULL DEFAULT '',
    name TEXT NOT NULL DEFAULT '',
    role TEXT NOT NULL DEFAULT '',
    enrollment_id TEXT NOT NULL DEFAULT '',
    enrolled_at_ms INTEGER NOT NULL DEFAULT 0,
    enrolled_by TEXT NOT NULL DEFAULT ''
);

-- Every certificate an authority issued (serial in lowercase hex); feeds revocation lists.
CREATE TABLE mesh_certificates (
    serial TEXT NOT NULL PRIMARY KEY,
    node_id TEXT NOT NULL DEFAULT '',
    generation INTEGER NOT NULL DEFAULT 0,
    not_before_ms INTEGER NOT NULL DEFAULT 0,
    not_after_ms INTEGER NOT NULL DEFAULT 0,
    issued_by TEXT NOT NULL DEFAULT ''
);

CREATE INDEX mesh_certificates_by_node ON mesh_certificates (node_id, generation, serial);

-- Permanent revocations: the authorization truth for the peer protocol.
CREATE TABLE mesh_revocations (
    node_id TEXT NOT NULL PRIMARY KEY,
    revoked_at_ms INTEGER NOT NULL DEFAULT 0,
    revoked_by TEXT NOT NULL DEFAULT '',
    reason TEXT NOT NULL DEFAULT ''
);

-- Each authority's newest revocation list; the authority is its row's only writer.
CREATE TABLE mesh_crls (
    authority_id TEXT NOT NULL PRIMARY KEY,
    crl_number INTEGER NOT NULL DEFAULT 0,
    crl_pem TEXT NOT NULL DEFAULT '',
    revoked_count INTEGER NOT NULL DEFAULT 0,
    issued_at_ms INTEGER NOT NULL DEFAULT 0
);

-- One-time enrollment secrets: only the SHA-256 of the token is stored.
CREATE TABLE mesh_enrollments (
    enrollment_id TEXT NOT NULL PRIMARY KEY,
    token_hash TEXT NOT NULL DEFAULT '',
    name TEXT NOT NULL DEFAULT '',
    role TEXT NOT NULL DEFAULT '',
    node_id TEXT NOT NULL DEFAULT '',
    expires_at_ms INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL DEFAULT ''
);

-- An enrollment's consumption; written once by the authority that accepted it.
CREATE TABLE mesh_enrollment_uses (
    enrollment_id TEXT NOT NULL PRIMARY KEY,
    node_id TEXT NOT NULL DEFAULT '',
    used_at_ms INTEGER NOT NULL DEFAULT 0,
    used_by TEXT NOT NULL DEFAULT ''
);

-- Where each member says it can be reached; written only by that member. Connection hints:
-- every connection re-verifies the peer's certificate.
CREATE TABLE mesh_endpoints (
    node_id TEXT NOT NULL PRIMARY KEY,
    endpoints_json TEXT NOT NULL DEFAULT '{}',
    region TEXT NOT NULL DEFAULT '',
    zone TEXT NOT NULL DEFAULT '',
    updated_at_ms INTEGER NOT NULL DEFAULT 0
);
