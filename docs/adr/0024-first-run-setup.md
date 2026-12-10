# ADR-0024: First-run setup with a revocable bootstrap token

- Status: Accepted (2026-12-07). Implemented and tested: unit tests, the provisioner's tests
  (`apps/server/src/bootstrap.rs`), the live tests of a bootstrap token across a mesh, and the Helm end-to-end suite.
- Amends: ADR-0015 (the bootstrap token, `setup_required`, the public endpoints) and ADR-0004 (a second exception to
  the one-writer rule). Supersedes one rationale in ADR-0022.

## Context

The first administrator of an install had to come from the node's shell (`meshuptime users create-admin`, run with
`docker compose exec` or `kubectl exec`), or from a bootstrap token the operator configured by hand. That token was an
in-memory configuration secret: it could not be listed or revoked without a restart, and it worked on the nodes that
had the file. The console showed a Compose-only command on its login page, which was wrong for Helm users.

The aim is a first administrator with no command, on two paths fed by one token: in the console, and headless through
the API.

## Decision

- **One replicated bootstrap credential.**
  - It has credential kind `bootstrap` (prefix `mub_`), no owning user, and is stored hash-only in `credentials` and
    replicated, like a cluster token.
  - It authenticates as `Principal::Bootstrap { credential_id }`: all permissions, may mint, exempt from the recent
    sign-in check, audit actor `bootstrap-admin`. Reusing the principal leaves the authorization matrix and ADR-0022's
    rule that a token can never mint unchanged.
  - It is listed by `GET /api/v1/tokens?kind=bootstrap` and revoked by `DELETE /api/v1/tokens/{id}`.
  - It authenticates from the replicated store, so it does not work while storage (Corrosion) is down.
- **Two sources.**
  - **User-defined:** `auth.bootstrap_token_file`, at least 32 bytes and random. Its credential id is derived from the
    secret by a fast hash, and the id appears in listings and audit, so a guessable secret would be a weak token. The
    server refuses a value that starts with a token prefix (`mus_`, `mut_`, `mue_`, `muc_`, `mub_`).
  - **Generated:** the node that founded the mesh, with no file configured, mints `mub_<id>_<secret>` and logs it once.
- **Provisioning.** The provisioner starts after all listeners bind. File credentials are inserted only if absent.
  Only a founder that has not settled can insert immediately into a fresh mesh database. All other fresh replicas,
  including a settled founder with a replaced database, wait for verified sync before inserting the file's row.
  A readiness timeout alone is not evidence of sync. The local `mesh/bootstrap.actor` records the database's
  Corrosion actor from the write receipt; restarting does not give a different actor the original one's privileges.
- **Revocation marks and never deletes.**
  - The mark is a row in the new table `credential_marks` (schema 8, `0017_credential_marks.sql`): `credential_id`,
    `revoked_at_ms` and `retires_credential_id`. The credential row is unchanged, so an upgraded node's credential
    writes carry no column an older node lacks.
  - Bootstrap rows are never deleted or compacted, and never set `expires_at_ms`. Deleting would break on Corrosion's
    reuse of a deleted key (#596), and the mounted file would bring the token back.
  - The mark row is the tombstone. It lives apart from the credential, so inserting the credential again can't clear it.
- **Generation and logging.**
  - Only the founder generates, and only when no file is configured. It checks for users and bootstrap credentials
    (live or revoked) after warm-up ends and generates only if both are absent. On the first start with a newly
    minted mesh CA there cannot be older peers, so this check runs immediately. It stores the credential first
    and logs it afterwards, once, at INFO, in a line that says
    "bootstrap token generated", with the token in the `bootstrap_token` field.
  - The founder is the node whose `init` created the mesh: it wrote the marker `mesh/founder`. Meshes founded before
    this change have no marker, and have users, so they never generate.
  - **The right to generate is used up once**, recorded in `mesh/founder.settled` next to the marker. A founder that
    loses its database but keeps its data directory never generates again, and says nothing.
  - Joiners never generate and never log a token.
- **`POST /api/v1/setup`.**
  - Only the bootstrap principal may call it. It creates an administrator and an enrollment, and finishing that
    enrollment revokes the bootstrap credential that called `/setup`.
  - Setup is open until any user has a passkey. Errors: `bootstrap-invalid` (401), `setup-complete` (409, a passkey
    exists) and `username-taken` (409). It is rate-limited to 10 per minute with a burst of 5, per client address,
    before the token is checked.
  - Calling again with the same username while its administrator has no passkey issues a fresh enrollment and the old
    one stops working, so a failed ceremony or a reloaded page resumes.
  - Only the credential used for the last `/setup` call for that user is retired. A resume with another bootstrap token
    retires that one, and the first stays live until someone revokes it.
- **`setup_required` now means "no user has a passkey"**, on the local replica. It stays true between "administrator
  created" and "passkey enrolled", so the console does not send the operator away mid-setup, and turns false as soon as
  any passkey exists.
- **Headless.** The token is a bearer credential. Automation creates users and cluster tokens with it, then revokes it
  with `DELETE /api/v1/tokens/{id}`. Nothing revokes it automatically, and a headless administrator's enrollment never
  retires it.
- **The CLI stays.** `users create-admin` and `users enroll` are the recovery path.

### Exceptions this ADR records

- **ADR-0004's one-writer rule, a second time.** The existing exception is identity rows (`monitors`), where every
  column is merge-invariant. This one has two parts:
  - Every node writes the same row for a user-defined token, so the values are byte-identical: the same id, hash,
    kind and name, `created_at_ms = 0`, a nil `created_by_node` and the bootstrap principal as writer.
  - The revocation mark is written by several nodes with different values (any administrator node, at different
    times). The merge keeps the larger timestamp, and a mark only ever goes from `NULL` to set, so every outcome is a
    revoked credential.
- **"Plaintext only in the issuing response" (security-model.md).** The generated token is also logged, once. It is
  bounded: the token is single-purpose, the line is logged once on the founder only, after the credential is stored,
  and the token is revoked when setup finishes in the console. The log line is the one place a plaintext credential
  is written outside a response.

## Accepted risks

- **Revocation follows replication.** A live replica can continue to accept a token until the revocation reaches
  it. A fresh replica waiting for sync does not provision a file token just because warm-up timed out.
- **A founder that loses its database.** A settled founder that loses its database but keeps `mesh/founder.settled`
  generates nothing and logs nothing. Without another member to sync from, recover a wiped mesh of one with
  `meshuptime users create-admin`. Mounting a file is not a substitute for that sync.
- **A refounded mesh.** If the founder's whole volume is lost while every peer is down, pod 0 founds the mesh again
  with a new marker and an empty replica, and may generate and log a token though setup finished long ago. When the
  peers return the new row merges into the mesh. After recovering a lost founder, list `bootstrap` tokens and revoke
  any you did not expect.
- **Two administrators.** Two `/setup` calls on two nodes before replication can create two administrators. Both
  callers hold the bootstrap token, and users have no cross-node uniqueness already (ADR-0015).
- **Rolling upgrades.** A node on the previous schema quarantines the new kind: it never authenticates with a
  bootstrap row, lists it or deletes it. Its own path still accepts the configured file, so a user-defined token works
  everywhere during a rollout, and a revocation takes effect on a node when it is upgraded. An older build that
  finishes a setup enrollment does not revoke the token. See `docs/architecture/schema-rollout.md`, schema 8.

## Alternatives considered

- **Keep the token in configuration and add a generated one in a file.** Rejected: a generated token would work only on
  the founding node, so the console would have to reach that pod, and revoking would still mean editing files and
  restarting.
- **A separate short setup code for the console.** Rejected: two secrets where one was asked for.
- **A `minting` flag on cluster tokens.** Rejected: it turns ADR-0022's "a token can never mint" into a check on row
  data at every call site.
- **Revoking by deleting the row, or by setting `expires_at`.** Rejected: see above. Compaction deletes expired rows of
  every kind, and the mounted file would bring the token back.
- **Unclaimed setup ("the first visitor becomes administrator").** Rejected: only a bootstrap-token holder may create
  the first administrator.

## Consequences

- Compose, Helm and bare-host installs reach a signed-in first administrator with no command, and a headless install
  gets a full-administrator API credential with no console and no CLI.
- The bootstrap token is listable and revocable mesh-wide with no configuration edit and no restart.
- **ADR-0022's reason for rejecting the bootstrap token no longer holds.** It was "not revocable or listable"; it is
  now both. ADR-0022's other reasons (one of it, and it grants everything) stand, and a cluster token is still the
  right credential for long-lived automation.
- The OpenAPI contract gains `POST /api/v1/setup` and the `bootstrap` token kind, so the SDK and the console's types
  are regenerated, and the Terraform provider learns the new kind.
- `docs/architecture/security-model.md` lists `/setup` among the endpoints reachable before sign-in, authenticated by
  the bootstrap token.
