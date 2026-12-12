import createOpenApiClient, { type Client, type Middleware } from "openapi-fetch";

import type { components, paths } from "./generated/schema.js";
import { type ReportStreamEvent, streamReport } from "./stream.js";

export type { components, paths };
export {
  IncompleteStreamError,
  type Problem,
  UndercroftError,
  UnexpectedResponseError,
  retryAfterSeconds,
} from "./errors.js";
export { MAX_SSE_BYTES, SseLimitError, parseSse, type SseEvent } from "./sse.js";
export type { CatchCard, ReportStreamEvent, ReportSummary } from "./stream.js";

export type PropertyReport = components["schemas"]["PropertyReport"];
export type SavedReport = components["schemas"]["SavedReport"];
/**
 * The values the API sends today. The API may add more: compare with a `default`
 * branch rather than assuming these are all. Nothing here validates at runtime, so an
 * unknown value reaches your code unchanged.
 */
export type Severity = components["schemas"]["Severity"];
export type UnavailableReason = components["schemas"]["UnavailableReason"];

export interface ClientOptions {
  /** Where the API lives, e.g. `https://api.example.com`. */
  baseUrl: string;
  /**
   * An API key, `uc_live_<public id>_<secret>`. It is sent as
   * `Authorization: Bearer <key>` on every request and never logged. Omit it only
   * for a local server run with `UNDERCROFT_REQUIRE_API_KEY=false`.
   */
  apiKey?: string;
  /** A `fetch` to use instead of the global one (tests, polyfills, retries). */
  fetch?: typeof fetch;
}

export interface UndercroftClient {
  /**
   * The typed REST client (openapi-fetch). Each call resolves to
   * `{ data, error, response }`; `error` is a `Problem` on a 4xx or 5xx.
   */
  api: Client<paths>;
  /** Streams a report as it is built. See `streamReport`. */
  streamReport(
    query: { postcode: string; uprn?: string },
    options?: { signal?: AbortSignal },
  ): AsyncGenerator<ReportStreamEvent, void, undefined>;
}

/** Makes a client for one API and (optionally) one API key. */
export function createClient(options: ClientOptions): UndercroftClient {
  const fetchImpl: typeof fetch = options.fetch ?? ((input, init) => globalThis.fetch(input, init));
  const authorization = options.apiKey === undefined ? undefined : `Bearer ${options.apiKey}`;

  const auth: Middleware = {
    onRequest({ request }) {
      if (authorization) request.headers.set("Authorization", authorization);
      return request;
    },
  };
  const api = createOpenApiClient<paths>({ baseUrl: options.baseUrl, fetch: fetchImpl });
  api.use(auth);

  return {
    api,
    streamReport(query, streamOptions) {
      const headers = new Headers();
      if (authorization) headers.set("Authorization", authorization);
      return streamReport({
        baseUrl: options.baseUrl,
        headers,
        fetch: fetchImpl,
        query,
        signal: streamOptions?.signal,
      });
    },
  };
}
