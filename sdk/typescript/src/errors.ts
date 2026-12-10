import type { components } from "./schema.js";

export type Problem = components["schemas"]["Problem"];
/** A validation failure: the field's dotted path and what is wrong with it. */
export type FieldError = components["schemas"]["FieldError"];
/** A request value another resource already holds (`slug-taken`, `domain-taken`). */
export type ProblemConflict = components["schemas"]["ProblemConflict"];

/** An error response of the API, from its RFC 9457 problem details. */
export class ProblemError extends Error {
  override readonly name = "ProblemError";
  readonly status: number;
  /** Stable machine-readable code, e.g. `not-found`; `unknown` when the body was not problem details. */
  readonly code: string;
  readonly title: string;
  readonly detail: string | undefined;
  /** Correlates with the server's logs and the `x-request-id` response header. */
  readonly requestId: string | undefined;
  readonly problem: Problem | undefined;
  /** Validation failures (`validation-failed`): only well-formed items, `[]` when there are none. */
  readonly errors: readonly FieldError[];
  /** Clashing request values (`slug-taken`, `domain-taken`): only well-formed items, `[]` when none. */
  readonly conflicts: readonly ProblemConflict[];

  constructor(status: number, body?: unknown, fallbackRequestId?: string | null) {
    const problem = isProblem(body) ? body : undefined;
    const title = problem?.title ?? `HTTP ${status}`;
    const detail = typeof problem?.detail === "string" ? problem.detail : undefined;
    const bodyRequestId =
      typeof problem?.request_id === "string" ? problem.request_id : undefined;
    super(detail ?? title);
    this.status = status;
    this.code = problem?.code ?? "unknown";
    this.title = title;
    this.detail = detail;
    this.requestId = bodyRequestId ?? fallbackRequestId ?? undefined;
    this.problem = problem;
    this.errors = wellFormed(problem?.errors, (i): i is FieldError => hasStrings(i, "path", "message"));
    this.conflicts = wellFormed(
      problem?.conflicts,
      (i): i is ProblemConflict => hasStrings(i, "path", "value"),
    );
  }

  /** Reads problem details from a non-2xx response; a body that is not JSON is ignored. */
  static async fromResponse(response: Response): Promise<ProblemError> {
    let body: unknown;
    try {
      body = await response.json();
    } catch {
      body = undefined;
    }
    return new ProblemError(response.status, body, response.headers.get("x-request-id"));
  }
}

function hasStrings(item: unknown, a: string, b: string): boolean {
  if (typeof item !== "object" || item === null) return false;
  const o = item as Record<string, unknown>;
  return typeof o[a] === "string" && typeof o[b] === "string";
}

function wellFormed<T>(items: unknown, ok: (item: unknown) => item is T): T[] {
  return Array.isArray(items) ? items.filter(ok) : [];
}

function isProblem(body: unknown): body is Problem {
  return (
    typeof body === "object" &&
    body !== null &&
    typeof (body as Problem).code === "string" &&
    typeof (body as Problem).title === "string"
  );
}

/** The shape of an openapi-fetch result (loose, so it infers the same with or without exactOptionalPropertyTypes). */
export interface FetchResult {
  data?: unknown;
  error?: unknown;
  response: Response;
}

/** `data` of a successful result, or a thrown {@link ProblemError}. */
export function unwrap<R extends FetchResult>(result: R): Exclude<R["data"], undefined> {
  if (result.error !== undefined || !result.response.ok) {
    throw new ProblemError(
      result.response.status,
      result.error,
      result.response.headers.get("x-request-id"),
    );
  }
  return result.data as Exclude<R["data"], undefined>;
}
