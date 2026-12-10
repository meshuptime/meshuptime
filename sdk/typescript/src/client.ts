import createOpenApiClient, { type Client } from "openapi-fetch";
import type { paths } from "./schema.js";

export interface ClientOptions {
  /** The node's address, e.g. `https://meshuptime.example.com`. */
  baseUrl: string;
  /** An API token (`mut_…`), sent as a bearer token. */
  token?: string | undefined;
  /** A replacement for the global `fetch`. */
  fetch?: typeof globalThis.fetch | undefined;
  /** Headers to send with every request. */
  headers?: Record<string, string> | undefined;
}

export type MeshuptimeClient = Client<paths>;

/** An openapi-fetch client typed over the whole API. Wrap results in {@link unwrap} to throw on errors. */
export function createClient(options: ClientOptions): MeshuptimeClient {
  const headers: Record<string, string> = { ...options.headers };
  if (options.token) headers.Authorization = `Bearer ${options.token}`;
  return createOpenApiClient<paths>({
    baseUrl: options.baseUrl,
    headers,
    ...(options.fetch ? { fetch: options.fetch } : {}),
  });
}
