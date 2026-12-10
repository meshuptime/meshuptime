import { describe, expect, it, vi } from "vitest";
import { createClient, ProblemError, unwrap } from "../src/index.js";

function json(body: unknown, init: ResponseInit & { type?: string } = {}) {
  const { type = "application/json", ...rest } = init;
  return new Response(JSON.stringify(body), {
    ...rest,
    headers: { "content-type": type, ...(rest.headers as Record<string, string> | undefined) },
  });
}

describe("createClient", () => {
  it("sends the bearer token and requests the typed path", async () => {
    const fetch = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) => json({ items: [] }));
    const client = createClient({ baseUrl: "http://node:8080", token: "mut_secret", fetch });
    const { data } = await client.GET("/api/v1/monitors", { params: { query: { limit: 5 } } });
    expect(data).toEqual({ items: [] });
    const req = fetch.mock.calls[0]![0] as Request;
    expect(req.url).toBe("http://node:8080/api/v1/monitors?limit=5");
    expect(req.headers.get("authorization")).toBe("Bearer mut_secret");
  });

  it("sends no authorization without a token, and keeps extra headers", async () => {
    const fetch = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) => json({ items: [] }));
    const client = createClient({ baseUrl: "http://node", fetch, headers: { "x-trace": "t" } });
    await client.GET("/api/v1/monitors");
    const req = fetch.mock.calls[0]![0] as Request;
    expect(req.headers.has("authorization")).toBe(false);
    expect(req.headers.get("x-trace")).toBe("t");
  });
});

describe("ProblemError with malformed bodies", () => {
  const base = { type: "t", title: "Bad", status: 422, code: "validation-failed" };

  it("takes detail and request_id only when they are strings", () => {
    const e = new ProblemError(422, { ...base, detail: 42, request_id: { id: 1 } }, "hdr-id");
    expect(e.detail).toBeUndefined();
    expect(e.message).toBe("Bad");
    expect(e.requestId).toBe("hdr-id");
    const none = new ProblemError(422, { ...base, detail: { x: 1 }, request_id: 7 });
    expect(none.detail).toBeUndefined();
    expect(none.message).toBe("Bad");
    expect(none.requestId).toBeUndefined();
  });

  it("exposes errors and conflicts as arrays of well-formed items", () => {
    const e = new ProblemError(422, {
      ...base,
      errors: [
        { path: "slug", message: "taken" },
        { path: 1, message: "bad path" },
        { path: "x" },
        null,
        "str",
      ],
      conflicts: [{ path: "domains.0", value: "a.example" }, { path: "slug", value: 3 }, 5],
    });
    expect(e.errors).toEqual([{ path: "slug", message: "taken" }]);
    expect(e.conflicts).toEqual([{ path: "domains.0", value: "a.example" }]);
  });

  it("gives empty arrays when errors or conflicts are absent or not arrays", () => {
    const e = new ProblemError(409, { ...base, errors: { path: "a" }, conflicts: "nope" });
    expect(e.errors).toEqual([]);
    expect(e.conflicts).toEqual([]);
    expect(new ProblemError(500).errors).toEqual([]);
    expect(new ProblemError(500, "<html>").conflicts).toEqual([]);
  });

  it("keeps the problem object as received", () => {
    const body = { ...base, detail: "d" };
    expect(new ProblemError(422, body).problem).toBe(body);
  });
});

describe("unwrap", () => {
  it("returns the data of a successful result", async () => {
    const client = createClient({ baseUrl: "http://node", fetch: async () => json({ items: [] }) });
    expect(unwrap(await client.GET("/api/v1/monitors"))).toEqual({ items: [] });
  });

  it("throws a ProblemError carrying the problem details", async () => {
    const problem = {
      type: "urn:meshuptime:problem:not-found",
      title: "Not found",
      status: 404,
      code: "not-found",
      detail: "no such monitor",
      request_id: "req-1",
    };
    const client = createClient({
      baseUrl: "http://node",
      fetch: async () => json(problem, { status: 404, type: "application/problem+json" }),
    });
    const result = await client.GET("/api/v1/monitors");
    const error = (() => {
      try {
        unwrap(result);
      } catch (e) {
        return e;
      }
    })();
    expect(error).toBeInstanceOf(ProblemError);
    expect(error).toMatchObject({
      name: "ProblemError",
      status: 404,
      code: "not-found",
      title: "Not found",
      detail: "no such monitor",
      requestId: "req-1",
      message: "no such monitor",
    });
  });

  it("describes an error that is not problem details by its status", async () => {
    const client = createClient({
      baseUrl: "http://node",
      fetch: async () => new Response("<html>bad gateway</html>", { status: 502 }),
    });
    const result = await client.GET("/api/v1/monitors");
    expect(() => unwrap(result)).toThrow(ProblemError);
    try {
      unwrap(result);
    } catch (e) {
      expect(e).toMatchObject({ status: 502, code: "unknown", requestId: undefined });
    }
  });
});
