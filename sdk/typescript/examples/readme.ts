// The code the guide (docs/guide/typescript-sdk.md) quotes; `pnpm typecheck` compiles it in both modes.
import { createClient, paginate, ProblemError, subscribe, unwrap } from "../src/index.js";

const baseUrl = "https://meshuptime.example.com";
const token = "mut_…";

export async function clientExample() {
  // #region client
  const client = createClient({ baseUrl, token });

  const monitors = unwrap(await client.GET("/api/v1/monitors", { params: { query: { limit: 50 } } }));
  // #endregion client
  return monitors.items;
}

export async function errorExample(client: ReturnType<typeof createClient>, id: string) {
  // #region errors
  try {
    unwrap(await client.GET("/api/v1/monitors/{id}", { params: { path: { id } } }));
  } catch (e) {
    if (e instanceof ProblemError && e.code === "not-found") {
      /* … */
    }
  }
  // #endregion errors
}

export async function paginateExample(client: ReturnType<typeof createClient>) {
  // #region paginate
  for await (const monitor of paginate(async (cursor) =>
    unwrap(await client.GET("/api/v1/monitors", { params: { query: cursor ? { cursor } : {} } })),
  )) {
    console.log(monitor.name);
  }
  // #endregion paginate
}

export async function subscribeExample(refetchSnapshots: () => void) {
  // #region subscribe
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
  // #endregion subscribe
}
