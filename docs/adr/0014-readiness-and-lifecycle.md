# ADR-0014: Readiness, warm-up, and shutdown ordering

- Status: Accepted (2026-12-05)

## Context

The spec requires:

- §25: a network partition must not make an otherwise functional node unready.
- §26: define behavior for a newly joined node that has not synchronized, and for database write timeouts.

Docker sends SIGKILL 10 s after SIGTERM unless configured otherwise.

## Decision

- **Ready** requires all of:
  - local reads OK (a probe every 2 s);
  - a heartbeat write committed within the last 3 intervals (this catches a stuck write path, such as Corrosion
    write-lock stalls);
  - a compatible schema (checked every 60 s);
  - warm-up done;
  - the node not shutting down.

  Once a replica has verified its initial sync, a subsequent network partition alone never drains it.
- **Warm-up** applies only in mesh mode, when the local Corrosion database is fresh or has not yet met the configured sync requirement.
  - The node waits for at least one fresh peer heartbeat, `gaps == 0` when reported, and three consecutive equal row counts.
  - A managed full member admitted by a sponsor waits for verified sync by default, even across restarts. Completion
    records the Corrosion actor in `verified-sync.actor`. A different database cannot reuse that receipt. Existing
    members without a receipt must observe sync once when upgrading. An API/worker node has no local replica.
  - A founder or unmanaged mesh retains the 120 s timeout, after which it is flagged `sync: unverified`. An operator
    can select either policy explicitly with `[mesh] require_verified_warmup`. A standalone node does not warm up.
  - Corrosion exposes no documented "initial sync complete" signal, so this is a heuristic, and is documented as one.
- **Shutdown order:**
  1. Become not-ready immediately.
  2. Stop the heartbeat loop, waiting for any in-flight write.
  3. Write a `stopping` heartbeat, with a 2 s deadline.
  4. Drain HTTP, bounded by `http.shutdown_grace_ms`.

  Signal handlers are installed before any startup wait, and compose sets `stop_grace_period: 30s`.

## Consequences

- During warm-up a fresh node is withheld from load-balancer traffic, so it never serves an empty list as if it were
  authoritative.
- A node whose local writes stall for 15 s or more drains itself.
