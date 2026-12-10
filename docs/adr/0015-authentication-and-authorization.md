# ADR-0015: Authentication and authorization

- Status: Accepted (2026-12-05); implemented and tested (2026-12-06), on single nodes and across two replicating
  nodes (`apps/server/tests/live_auth_cluster.rs`).
- Supersedes: ADR-0010's interim single bootstrap token
- Amended by ADR-0024: the bootstrap token is a replicated, revocable credential, first-run setup runs through
  `POST /api/v1/setup`, and `setup_required` means "no user has a passkey".

## Context

Until now every `/api/v1/*` route took one bootstrap token (ADR-0010, interim). The coming frontend needs real accounts,
status pages need anonymous routes that are public on purpose, and automation needs tokens that can do less than an
administrator. All state replicates through Corrosion. Its rules shape the design:
- merges are per column;
- there are no unique indexes;
- a deleted primary key is never re-inserted (#596);
- each row has one writer (ADR-0004);
- every write fits one 8 KiB change chunk.

## Decision

**User decisions (2026-12-05).**
- **One team per install.** Each user has one install-wide role: `viewer`, `editor` or `admin`.
- **Passkeys only.** People sign in with WebAuthn passkeys and there are no passwords. This deliberately departs from
  spec §22's "Argon2id password hashing": there is no password to hash.
- **Read or write scopes per resource.** For example `monitors:read` and `monitors:write`; a write scope implies the
  matching read.
- **Built in Rust,** not Better Auth: that is a TypeScript library with its own database, and it does not fit a
  Corrosion mesh.

**Principals and permissions.**
- **Principals:** anonymous, a user session, a user's API token, the bootstrap token (optional or generated, a
  replicated credential that is listed and revoked like a token; a warning while the file is set; ADR-0024), and the operator CLI (`meshuptime users …`). ADR-0022 adds the cluster token, an API token with no owner.
- **Roles.** A role grants a fixed permission set:
  - `viewer`: `monitors:read`, `nodes:read`, `mesh:read`, `system:read`;
  - `editor`: adds `monitors:write`;
  - `admin`: everything, including `users:*`, `tokens:*` and `audit:read`.
  - ADR-0019 adds `incidents:*` and `status_pages:*` (viewers read, editors also write) and `notifications:*`, which
    only admins hold, to read as well: a channel shows its webhook URL and its recipients.
- **API tokens.** (A personal access token; cluster tokens are in ADR-0022.) An API token's effective permissions are its scopes intersected with its owner's *current* role, so
  a demotion takes effect on every token at once.
- **Authorization lives in the services.** The API extracts the principal and documents each operation's security in
  OpenAPI. A test checks every operation against seven kinds of caller, a cluster token among them
  (`crates/api/tests/authz_matrix.rs`).
- **Minting needs a real person.** Creating users, enrollment links or API tokens requires a browser session or the
  bootstrap token or the CLI, never an API token (403 `session-required`), so a token cannot mint another token.
- **Sensitive actions need a recent sign-in.** Role and status changes, deletion, passkey removal and minting need a
  session younger than 15 minutes (403 `reauthentication-required`).

**Credentials.**
- **Format.** Sessions, API tokens, cluster tokens (`muc`, ADR-0022) and enrollment links are opaque tokens: `mu{s|t|e|c}_<32 hex id>_<43 base64url>`.
- **Storage.** Only the SHA-256 is replicated, and revocation deletes the row.
- **Browser sessions.**
  - The cookie is `__Host-meshuptime-session` with `Path=/; HttpOnly; SameSite=Lax; Secure; Max-Age` (development:
    `meshuptime-session` without `Secure`).
  - State-changing requests carry `X-CSRF-Token`: HMAC-SHA256 keyed by the session token, never stored.

**Passkeys.**
- WebAuthn with resident (username-less) credentials, through webauthn-rs.
- The challenge between start and finish lives in memory on the node that started the ceremony: 5 minutes, single
  use, bounded.

**Users.**
- An immutable identity row plus append-only `user_events`, reduced per field.
- Role and profile follow the latest event by clock. Status `deleted` is terminal. Revocation cutoffs take the maximum.
- Deleting a user scrubs the username and the profile events. Audit details carry no personal data. (They may carry
  a cluster token's name, which belongs to no one: ADR-0022.)

**Audit and abuse controls.**
- **Audit log.** Every change to users and credentials writes an audit event in the same transaction. Entries are
  kept 90 days. Failed sign-ins go only to logs and metrics, so a brute force cannot flood replication.
- **Audit labels are resolved when the log is read (2026-12-07).** `GET /api/v1/audit-events` shows each event's
  `target.label` (a user's username, a token's or a passkey's name, and for a session its user's username) and
  `actor_label` (the current username of a `user:<id>` actor, or the name of a `token:<id>` cluster-token actor while
  it exists; none for `bootstrap` and `cli`). They are looked up for each page, one batched read per kind, and never
  stored in the event: deleting a user must erase its personal data, and audit rows are insert-only, so a name
  written into them could not be scrubbed. The one exception is a cluster token's name, which belongs to no one: its
  audit rows record it, and a revoked cluster token's target label falls back to it (ADR-0022).
  - Labels follow the read rules of the rest of the API: usernames and passkey names need `users:read`, token names
    `tokens:read`. A caller with `audit:read` alone sees ids, nothing it could not read elsewhere.
  - A label lookup that fails serves the page without labels instead of failing it: it is logged and counted in
    `meshuptime_audit_label_failures_total`.
  - Cost: an event shows its target's current name, or none once the target was deleted or erased (a revoked personal
    token, an ended session), not its name at the time; a storage problem shows as missing labels rather than an error.
- **Rate limits** are per node and per client IP. The client IP is the right-most `X-Forwarded-For` address that is
  not a trusted proxy.

## Alternatives considered

**Where sessions live**

| Approach | Verdict |
|---|---|
| Opaque session tokens stored hashed in Corrosion | **Chosen.** Same mechanism as API tokens; no key distribution; revocation replicates like any row |
| Stateless signed sessions with a mesh-wide key | Rejected: a new mesh secret to distribute, and revocation still needs replicated state |
| Per-node signing keys, public keys replicated in node rows | Deferred: verifies with no replication lag, but adds key rotation for the same trust as replicated rows |

**How mutable user state merges**

| Approach | Verdict |
|---|---|
| Append-only `user_events`, reduced per field | **Chosen.** Each event row has one writer; concurrent edits to different fields both survive; resolution is deterministic and auditable |
| One multi-writer `users` row relying on Corrosion's per-column merge | Rejected: a cutoff updated twice on one node beats a later cutoff written once elsewhere (merges compare `col_version` first), and it breaks ADR-0004 |
| Monitor-style snapshot revisions | Rejected: a concurrent profile edit could silently undo a "disable" |

**Where WebAuthn ceremony state lives**

| Approach | Verdict |
|---|---|
| In memory on the node that started the ceremony | **Chosen.** Single use and replay-safe; needs affinity behind a load balancer |
| Replicated in Corrosion | Rejected: anonymous traffic would cause replicated writes, and the finish may outrun replication |
| Encrypted state returned to the client | Rejected: needs a mesh-wide key, and a captured assertion could be replayed on another node |

## Consistency

| Operation | Guarantee |
|---|---|
| Create a user, register a passkey, create a token | Durable locally when acknowledged; visible on other nodes after replication |
| Revoke a token or passkey, logout, sign out everywhere, disable, delete, demote | Immediate on the node that did it. Elsewhere after replication, normally under a second (measured on loopback: a revoked token 0.1 s, a disable 0.5 s); a partitioned node honours the old state until it heals |
| Enrollment link single use | Per node: two nodes inside the replication window may both accept it, registering two passkeys for the same user |
| Sign-in | The ceremony is bound to the node that started it |
| Concurrent role, status or profile edits | Deterministic, by event clock; delete is terminal and wins |
| Last-admin guard and per-user limits | Best effort over the local view |
| Rate limits | Per node |

## Consequences

- No password database to protect, phish or leak. Account recovery is an administrator (or the node's CLI)
  issuing an enrollment link.
- **Behind a load balancer, sign-in needs session affinity** between a ceremony's start and finish.
- **Revocation has a replication window.** A stolen token keeps working on a partitioned node until it heals.
  Shortening that would need per-node signing keys (the deferred alternative).
- **A compromised node can still forge any row,** including users and credentials (ADR-0013): authentication is
  enforced by honest nodes, and the audit log records which node performed each action.
- **Token last-used tracking, OIDC, TOTP and organizations** are not built. Adding them later does not change the
  credential format.
