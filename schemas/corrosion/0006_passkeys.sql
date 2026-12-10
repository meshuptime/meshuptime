-- Registered WebAuthn passkeys: public key material only. Written once; deleted when the
-- passkey is removed or its user is deleted. Counters are never written back (rows stay
-- single-writer).
CREATE TABLE passkeys (
    passkey_id TEXT NOT NULL PRIMARY KEY,
    user_id TEXT NOT NULL DEFAULT '',
    credential_id TEXT NOT NULL DEFAULT '',
    name TEXT NOT NULL DEFAULT '',
    passkey_json TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    created_by_node TEXT NOT NULL DEFAULT ''
);

CREATE INDEX passkeys_by_user ON passkeys (user_id);
-- Sign-in looks passkeys up by the WebAuthn credential id the browser presents.
CREATE INDEX passkeys_by_credential ON passkeys (credential_id);
