import type { components } from "./generated/schema.js";

/** An RFC 9457 problem object, as the API sends it (`application/problem+json`). */
export type Problem = components["schemas"]["Problem"];

/**
 * The API refused a request with a problem response, or a stream reported one.
 *
 * `problem.type` is `urn:undercroft:problem:<slug>`; match on that, not on the
 * title. For 429 `rate-limited` and 503 `overloaded` / `report-expiring`,
 * `retryAfterSeconds` says how long to wait.
 */
export class UndercroftError extends Error {
  readonly status: number;
  readonly problem: Problem | undefined;
  readonly retryAfterSeconds: number | undefined;

  constructor(status: number, problem?: Problem, retryAfterSeconds?: number) {
    super(problem ? `${problem.title} (${status})` : `request failed (${status})`);
    this.name = "UndercroftError";
    this.status = status;
    this.problem = problem;
    this.retryAfterSeconds = retryAfterSeconds;
  }

  /** The problem's slug, e.g. `rate-limited`, if the body was a problem object. */
  get slug(): string | undefined {
    return this.problem?.type.split(":").pop();
  }
}

/**
 * A report stream ended without a `summary` event: the report failed.
 *
 * The cards received before it are not a complete report. Discard them and ask again.
 */
export class IncompleteStreamError extends Error {
  constructor() {
    super("the report stream ended without a summary: the report failed");
    this.name = "IncompleteStreamError";
  }
}

/** Seconds from a `Retry-After` header, if it holds a number of seconds. */
export function retryAfterSeconds(response: Response): number | undefined {
  const value = response.headers.get("retry-after");
  if (value === null || !/^\d+$/.test(value.trim())) return undefined;
  return Number(value);
}
