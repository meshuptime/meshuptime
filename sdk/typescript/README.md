# @meshuptime/sdk

A typed TypeScript client for the meshuptime API: a client over every endpoint, keyset pagination,
Problem Details errors, and a subscriber for the live event stream (`GET /api/v1/events`) that
reconnects with `Last-Event-ID` and jittered backoff.

The guide covers usage and the subscriber's reconnect contract:
[TypeScript SDK](../../docs/guide/typescript-sdk.md).

The types in `src/schema.d.ts` are generated from [`openapi/openapi.json`](../../openapi/openapi.json)
(`pnpm gen`); CI fails when they drift from the contract. Requires a runtime with `fetch` and
streaming response bodies (Node 18+, browsers, Deno, Bun).

## Build and test

Run pnpm from this directory.

```sh
corepack enable && corepack install
pnpm install
pnpm gen        # regenerate src/schema.d.ts from the contract
pnpm typecheck  # also compiles examples/readme.ts, the code the guide quotes
pnpm test       # includes a check that the guide quotes examples/readme.ts verbatim
pnpm build      # emits dist/
```
