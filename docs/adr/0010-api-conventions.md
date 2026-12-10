# ADR-0010: API conventions

- Status: Accepted (2026-12-05)

## Decision

- **Versioning.** REST under `/api/v1`; the version lives in the path.
- **Contract.** utoipa 6 generates OpenAPI 3.1 from the Rust handlers. Interactive docs are served by Scalar at `/docs`.
- **Errors** follow RFC 9457 Problem Details:
  - content type `application/problem+json`;
  - `type = urn:meshuptime:problem:<code>`;
  - extensions `code` and `request_id`;
  - validation errors carry `errors: [{path, message}]`;
  - internal details, SQL text and secrets never appear.

  | Code | Status |
  |---|---|
  | `invalid-request` | 400 |
  | `unauthorized` | 401 |
  | `not-found` | 404 |
  | `spec-unsupported` | 409 |
  | `monitor-deleted` | 410 |
  | `precondition-failed` | 412 |
  | `payload-too-large` | 413 |
  | `validation-failed`, `idempotency-key-reused` | 422 |
  | `too-many-streams` (an event stream beyond the node's or the caller's limit, ADR-0020) | 429, with `Retry-After` |
  | `storage-unavailable`, `write-outcome-unknown`, `overloaded`, `timeout` | 503, with `Retry-After` |
  | `internal` | 500 |

- **Pagination.** Opaque keyset cursors (base64url JSON) over immutable keys. `limit` defaults to 50 (maximum 200), and
  responses take the form `{items, next_cursor}`.
- **Writes:**
  - Optional `Idempotency-Key` (ADR-0006).
  - Optional `If-Match: "<revision_id>"`, checked against the local head under a per-monitor lock; a mismatch returns
    412.
  - A create returns 201 with `Location`.
- **Every response** carries `X-Meshuptime-Node: <node_id>`, so clients and support can tell which replica answered.
- **Consistency** is documented on every operation: a write is accepted locally and replicates asynchronously, and
  other nodes may lag (`consistency-model.md`).
- **Limits:**
  - JSON bodies: 64 KiB by default, 16 KiB on monitor routes.
  - Unknown fields are rejected.
  - A request timeout applies, and a concurrency limit with load shedding.
- **Authentication and authorization:** ADR-0015 (passkey users, roles, scoped API tokens, browser sessions with
  CSRF). It supersedes the interim single bootstrap token, which remains as an optional first-setup credential.

## Consequences

- The OpenAPI file is committed (`openapi/openapi.json`) and checked for drift by `cargo xtask openapi --check`.
  Contract tests validate real responses against it.
