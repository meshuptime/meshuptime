---
sidebar:
  order: 4
---

# TypeScript SDK

`@meshuptime/sdk` is a typed TypeScript client for the meshuptime API. It has four parts:

- a client for every endpoint;
- Problem Details errors;
- keyset pagination;
- a subscriber for the live event stream (`GET /api/v1/events`, see [live events](../architecture/events.md)).

The SDK lives in `sdk/typescript`. Its types (`src/schema.d.ts`) are generated from the OpenAPI document
(`openapi/openapi.json`), and CI fails when they drift from it. It needs a runtime with `fetch` and streaming response
bodies: Node 18 or later, browsers, Deno or Bun.

The code on this page is quoted from `sdk/typescript/examples/readme.ts`. `pnpm typecheck` compiles that file with and
without `exactOptionalPropertyTypes`, and a test fails if this page drifts from it.

## Build and test

The TypeScript SDK is distributed as source. Run pnpm from `sdk/typescript`:

```sh
corepack enable && corepack install
pnpm install
pnpm gen        # regenerate src/schema.d.ts from the contract
pnpm typecheck
pnpm test
pnpm build      # emits dist/
```

## Client

```ts
import { createClient, unwrap } from "@meshuptime/sdk";

const baseUrl = "https://meshuptime.example.com";
const token = "mut_…";

const client = createClient({ baseUrl, token });

const monitors = unwrap(await client.GET("/api/v1/monitors", { params: { query: { limit: 50 } } }));
```

- `token` is sent as `Authorization: Bearer …`.
- The `fetch` and `headers` options are accepted too.
- Paths, parameters, bodies and responses are all typed from the contract.

## Errors

openapi-fetch returns `{ data, error, response }`. `unwrap(result)` returns `data`, or throws a `ProblemError` built
from the RFC 9457 problem details. A `ProblemError` has these fields:

- `status`;
- `code`, stable, for example `not-found` (`unknown` when the body was not problem details);
- `title`;
- `detail`;
- `requestId`;
- `errors`, the validation failures (`{ path, message }`), and `conflicts`, the request values another resource holds
  (`{ path, value }`). Both are arrays, empty when there are none; a malformed item in the body is left out, and a
  `detail` or `request_id` that is not a string is ignored.

```ts
import { ProblemError, unwrap } from "@meshuptime/sdk";

try {
  unwrap(await client.GET("/api/v1/monitors/{id}", { params: { path: { id } } }));
} catch (e) {
  if (e instanceof ProblemError && e.code === "not-found") {
    /* … */
  }
}
```

## Pagination

`paginate` fetches pages lazily. It follows `next_cursor` until a page has none.

```ts
import { paginate, unwrap } from "@meshuptime/sdk";

for await (const monitor of paginate(async (cursor) =>
  unwrap(await client.GET("/api/v1/monitors", { params: { query: cursor ? { cursor } : {} } })),
)) {
  console.log(monitor.name);
}
```

## Event stream

```ts
import { subscribe } from "@meshuptime/sdk";

const stop = new AbortController();

await subscribe(
  { baseUrl, token, topics: ["health", "incidents"] },
  {
    signal: stop.signal,
    onEvent(event) {
      if (event.type === "monitor.health") console.log(event.data.name, event.data.state);
      // A large change arrives as one reload event: refetch that snapshot instead of patching it.
      if (event.type === "health.reload" || event.type === "incidents.reload") refetchSnapshots();
    },
    onResync: () => refetchSnapshots(),
    onError: (error, willRetry) =>
      console.error(error.message, willRetry ? "(retrying)" : "(stopped)"),
  },
);
```

- `subscribe` streams over `fetch`, so a bearer token works (`EventSource` cannot send one).
- The token goes in a header, never in the URL.
- The promise resolves when the subscription has stopped.
- `event.type` narrows `event.data` to the schema of that kind.
- `health.reload` and `incidents.reload` are ordinary events, not `onResync`: they mean "too much changed to send
  one event per item" (for health, more than 128 monitors in one evaluation), so refetch that topic's snapshot.
- [Live events](../architecture/events.md) describes the stream itself: topics and their scopes, event kinds,
  control events and limits.

### Reconnect contract

- **Resuming.** The last event `id` received is sent as `Last-Event-ID` on every reconnect. The `lastEventId` option
  seeds it.
- **When it reconnects.** It reconnects in these cases:
  - after a network error;
  - after an `end` event, or a stream the server closed;
  - after an HTTP 5xx or 408;
  - after a stream that stays silent for `idleTimeoutMs` (default 60 s; the server sends a keep-alive every 15 s).
- **The delay.** The wait has equal jitter: it is uniform between half the nominal delay and the whole of it.
  - The nominal delay starts at 1 s and doubles up to 30 s.
  - The half is never under 1 s. So the first reconnect waits 1–2 s, then 1–2 s, 2–4 s, 4–8 s and so on, up to
    15–30 s.
  - The server's `retry:` field replaces the 1 s base. It is clamped to 1–30 s, like the SDK's own delay.
  - The delay starts over once a complete event or a keep-alive has arrived on a connection. A connection that was
    accepted but stayed empty does not reset it.
  - The delay applies after every connection, even a clean close, so the subscriber cannot loop tightly.
- **`Retry-After`.** On 429 and 503, `Retry-After` is a lower bound on the wait. It is honoured up to one hour, with
  up to 25 % extra jitter.
- **A 200 that is not `text/event-stream`** (a proxy or a login page) is a retryable error.
- **`resync`** calls `onResync`: events were missed, or the id is unknown to this node, so refetch your snapshots.
  Streaming goes on. The kept id is sent again on reconnect, which may produce another `resync`, never a silent gap.
- **What stops it.** `revoked`, HTTP 400, 401 or 403, and a handler that throws stop the subscription. `onError` is
  called once with `willRetry` false, and it does not reconnect. A `ProblemError` carries the response's problem
  details.
- **Malformed event data** is reported through `onError(error, true)` and skipped. Event kinds this SDK does not
  know are ignored.
- **Aborting `signal`** closes the request, cancels any wait and stops all callbacks.

Ids belong to a node: after switching nodes, expect a `resync`.
