import {
  IncompleteStreamError,
  type Problem,
  UndercroftError,
  UnexpectedResponseError,
  retryAfterSeconds,
} from "./errors.js";
import type { components } from "./generated/schema.js";
import { parseSse } from "./sse.js";

export type CatchCard = components["schemas"]["CatchCard"];
export type ReportSummary = components["schemas"]["ReportSummary"];

/** An event from `GET /v1/report/stream`. */
export type ReportStreamEvent =
  | { type: "card"; card: CatchCard }
  | { type: "summary"; summary: ReportSummary };

export interface StreamRequest {
  /** Where the API lives, without a trailing slash needed. */
  baseUrl: string;
  /** Headers to send, including `Authorization`. */
  headers: Headers;
  fetch: typeof fetch;
  query: { postcode: string; uprn?: string };
  signal?: AbortSignal | undefined;
}

async function problemFrom(response: Response): Promise<UndercroftError> {
  let problem: Problem | undefined;
  try {
    problem = (await response.json()) as Problem;
  } catch {
    // Not JSON (a proxy's error page, say): report the status alone.
  }
  return new UndercroftError(response.status, problem, retryAfterSeconds(response));
}

/**
 * Streams a report from `GET /v1/report/stream`, yielding each card as its source
 * finishes and then the summary.
 *
 * Cards replace by `id`: keep the last one yielded for each. The generator throws
 * `UndercroftError` for a refusal before the stream starts, or for an `error` event
 * in it, and `IncompleteStreamError` when the stream ends without a `summary`.
 * `UnexpectedResponseError` means a 2xx that was not an event stream (a proxy's page), and
 * `SseLimitError` a line or event over 1 MiB. A dropped connection rejects with the
 * underlying network error. Treat all of these as a failed report: discard the cards and
 * ask again. Stopping early (`break`) closes the connection.
 */
export async function* streamReport(
  request: StreamRequest,
): AsyncGenerator<ReportStreamEvent, void, undefined> {
  const url = new URL(`${request.baseUrl.replace(/\/+$/, "")}/v1/report/stream`);
  url.searchParams.set("postcode", request.query.postcode);
  if (request.query.uprn !== undefined) url.searchParams.set("uprn", request.query.uprn);

  const headers = new Headers(request.headers);
  headers.set("Accept", "text/event-stream");
  const init: RequestInit = { method: "GET", headers };
  if (request.signal) init.signal = request.signal;
  const response = await request.fetch(url, init);

  if (!response.ok) throw await problemFrom(response);
  const contentType = response.headers.get("content-type");
  if (!contentType?.toLowerCase().startsWith("text/event-stream")) {
    await response.body?.cancel().catch(() => undefined);
    throw new UnexpectedResponseError(contentType);
  }
  if (!response.body) throw new IncompleteStreamError();

  for await (const event of parseSse(response.body)) {
    switch (event.event) {
      case "card":
        yield { type: "card", card: JSON.parse(event.data) as CatchCard };
        break;
      case "summary":
        yield { type: "summary", summary: JSON.parse(event.data) as ReportSummary };
        return;
      case "error": {
        const problem = JSON.parse(event.data) as Problem;
        throw new UndercroftError(problem.status, problem);
      }
      default:
        // An event this version does not know: skip it, so newer servers can add some.
        break;
    }
  }
  throw new IncompleteStreamError();
}
