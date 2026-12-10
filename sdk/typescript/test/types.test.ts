import { expectTypeOf, it } from "vitest";
import { createClient, paginate, unwrap, type Monitor } from "../src/index.js";

// `pnpm typecheck` compiles this file with and without exactOptionalPropertyTypes.
it("unwrap returns the data type, never undefined", async () => {
  const client = createClient({ baseUrl: "http://node", fetch: async () => new Response("{}") });
  const page = unwrap(await client.GET("/api/v1/monitors"));
  expectTypeOf(page.items).toEqualTypeOf<Monitor[]>();
  expectTypeOf(page).not.toBeUndefined();
});

it("paginate infers the item type from the page", () => {
  const client = createClient({ baseUrl: "http://node", fetch: async () => new Response("{}") });
  const items = paginate(async (cursor) =>
    unwrap(await client.GET("/api/v1/monitors", { params: { query: cursor ? { cursor } : {} } })),
  );
  expectTypeOf(items).toEqualTypeOf<AsyncGenerator<Monitor, void, undefined>>();
});
