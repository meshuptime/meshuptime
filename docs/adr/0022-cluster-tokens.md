# ADR-0022: Cluster tokens

- Status: Accepted (2026-12-06). Implemented and tested: unit tests, the authorization matrix, and
  `cli_mints_a_cluster_token_that_works` (`apps/server/tests/live_auth.rs`).
- Amends: ADR-0015's list of principals.

## Context

Automation (Terraform, CI, a headless install) outlives the people who set it up. Every API token so far belongs to a
user: its scopes are capped by the owner's role, its actor is `user:<id>`, and it stops working when the user is
disabled or deleted. The bootstrap token is ownerless, but it is a configuration secret: it is never stored, so it
cannot be listed, audited by id or revoked without a restart.

## Decision

- **A new kind.** A cluster token has credential kind `cluster_token` and token prefix `muc` (personal access tokens
  keep `mut`). It has no owning user: the stored `user_id` is empty, and only this kind may have an empty owner.
- **Permissions are exactly its scopes.** There is no role to intersect with. Disabling or deleting a user leaves
  cluster tokens alone, which is the point of them.
- **Who mints.** Only a person (a recent administrator session), the bootstrap token or the CLI
  (`meshuptime tokens create`). A cluster token or a personal token can never mint credentials, as before. The minter
  needs `tokens:write` and may grant only scopes it holds. At most 100 cluster tokens exist; expiry is 1 to 3650 days,
  or none.
- **Recency.** Tokens skip the recent-sign-in check, as personal tokens do: there is no sign-in to be recent.
- **Actor.** Audit events, revision authors and the idempotency namespace use `token:<id>`, where `<id>` is the
  credential id in its hyphenated UUID form. The audit API shows the token's name as `actor_label` while the token
  exists (with `tokens:read`, ADR-0015's read-time labels).
- **Name in audit details.** `token.created` and `token.revoked` of a cluster token record its name in `details`:
  revoking deletes the credential, and the name is what identifies the token in the log afterwards. A cluster token
  belongs to no one, so its name is not personal data. A personal token's name may be, and audit rows are
  insert-only, so it is never written there; it is resolved when the log is read, while the token exists.
- **Management.** `GET/POST /api/v1/tokens`, `GET/DELETE /api/v1/tokens/{id}` for administrators, and
  `meshuptime tokens create|list|revoke` on a node. The secret is shown once; only its SHA-256 hash is stored and
  replicated.
- **Rolling upgrade.** Older nodes quarantine the unknown kind, so during an upgrade a cluster token works only on
  upgraded nodes. No schema change is needed.

## Alternatives considered

- **Service-account users.** Rejected: they add fake people to the user list and couple automation to the role model,
  and passkey-less users complicate every user-facing flow.
- **Reusing the bootstrap token.** Rejected: it is not revocable or listable, there is one of it, and it grants
  everything. (Since ADR-0024 the bootstrap token is listable and revocable, so the first reason no longer holds; the
  others do.)

## Consequences

- Automation has revocable, auditable, least-privilege credentials that survive staff changes.
- "A token cannot outgrow its owner" now holds for personal tokens only; a cluster token is as powerful as the scopes
  its minter chose, so administrators should grant the narrowest set and set an expiry.
- A leaked cluster token cannot be demoted by changing a role; revoke it (immediate locally, about a second to
  replicate).
- The bearer-token documentation and the authorization matrix distinguish the two kinds.
