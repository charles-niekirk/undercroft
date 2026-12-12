# @undercroft/client

A TypeScript client for the [Undercroft API](../../docs/API.md): UK property reports as
Catch Cards.

The types are generated from [`openapi.json`](../../openapi.json) with
[openapi-typescript](https://openapi-ts.dev/), and requests go through
[openapi-fetch](https://openapi-ts.dev/openapi-fetch/). The only hand-written parts are the
API-key handling, the error types and the report stream ([`src/`](src)).

The generated types are not committed. `npm run generate` writes them to
`src/generated/schema.d.ts` (and `build` and `test` run it first), so they can never lag
behind `openapi.json`, and CI's drift check on that file covers this SDK too.

It needs Node 20 or later, or any runtime with `fetch` and web streams (browsers, Deno, Bun).

## Build and test

```bash
cd sdks/typescript
npm ci
npm test          # generates the types, then runs vitest
npm run build     # generates the types, then compiles to dist/
```

## Use

```ts
import { createClient, UndercroftError } from "@undercroft/client";

const undercroft = createClient({
  baseUrl: "https://api.example.com",
  apiKey: process.env.UNDERCROFT_API_KEY, // uc_live_…, from `undercroft keys create`
});

// A UPRN is a string everywhere: never a number.
const { data, error, response } = await undercroft.api.GET("/v1/report", {
  params: { query: { postcode: "ZZ1 1ZZ", uprn: "900000000001" } },
});

if (error) {
  // `error` is a problem+json object. 429 and 503 may say when to retry.
  console.error(error.type, response.headers.get("retry-after"));
} else {
  for (const card of data.cards) console.log(card.severity, card.id, card.title);
}
```

Every operation is on `undercroft.api`: `GET /v1/report`, `GET /v1/report/stream`,
`POST /v1/reports`, `GET /v1/reports/{id}`, `GET /v1/postcodes/{postcode}/addresses` and
`GET /v1/sources`, typed from the spec. Call the stream through `undercroft.streamReport`
below, not `api.GET`.

### Authentication

Pass the key to `createClient`. It is sent as `Authorization: Bearer <key>` on every request
and is not logged or stored anywhere else. Keep it on a server: a key shipped in a web page
is public. A browser app should call its own backend, which holds the key.

Omit `apiKey` only against a local server run with `UNDERCROFT_REQUIRE_API_KEY=false`.

### Streaming a report

`GET /v1/report/stream` sends each card as soon as its source answers, as
[Server-Sent Events](https://html.spec.whatwg.org/multipage/server-sent-events.html).
OpenAPI cannot describe that, so `streamReport` is hand-written. It uses `fetch`, not
`EventSource`, because `EventSource` cannot send an `Authorization` header.

```ts
const cards = new Map<string, CatchCard>();

try {
  for await (const event of undercroft.streamReport({ postcode: "ZZ1 1ZZ" })) {
    if (event.type === "card") {
      cards.set(event.card.id, event.card); // cards replace by id: keep the last
    } else {
      const { summary } = event; // the report minus its cards; last event
      const ordered = summary.card_ids.map((id) => cards.get(id));
    }
  }
} catch (error) {
  if (error instanceof IncompleteStreamError) {
    // the stream ended without a summary
  }
}
```

The event payloads are the generated `CatchCard` and `ReportSummary` types. Leaving the
loop early (`break`, or an exception in your loop body) closes the connection, and you can
also pass `{ signal }` as the second argument to cancel. Either way the server stops the
report's work.

**A stream that ends without a `summary` is a failed report.** `streamReport` throws
`IncompleteStreamError` then, and `UndercroftError` for an `error` event or a refusal before
the stream starts (a bad postcode, 401, 429). `UnexpectedResponseError` means a 2xx that was
not `text/event-stream` (a proxy's page, say), and `SseLimitError` a line or event over 1 MiB.
A dropped connection rejects with the network error. In every case discard the cards you have and ask again; a partial set of cards is not
a report, and a missing card is not a clear one.

### Errors

Problem responses are RFC 9457 `application/problem+json`, typed as `Problem`.
`UndercroftError` (thrown by the stream) carries `status`, `problem`, `slug` (for example
`rate-limited`) and `retryAfterSeconds`. For REST calls, `retryAfterSeconds(response)` reads
the header. Honour it on 429 `rate-limited` and 503 `overloaded`. On 503 `report-expiring`
from `POST /v1/reports`, retry after the header's time and the report is built with fresh data. On 429
`saved-report-limit` from `POST /v1/reports`, the key holds as many unexpired saved reports
as it may; the header says when enough have expired to save again.

A saved report (`GET /v1/reports/{id}`) that is past its `expires_at` answers 404
`saved-report-not-found`, the same as an id that never existed. Save a new one to keep it longer.

### Types worth knowing

- **UPRNs are strings** (`Uprn` is `string`), in requests and responses.
- **`Severity` and `UnavailableReason` are closed string unions** of the values the API sends
  today. Nothing validates responses at runtime, so a value added in a later API version
  reaches your code unchanged, but the compiler will not make you handle it. Write a
  `default` branch, and treat an unknown severity like `INFO`, never as `CLEAR`.
- `details` and `geometry` on a card are free-form JSON objects (`Record<string, unknown>`).

## Versioning

The SDK is built from the `openapi.json` at the same commit, so it describes that version of
the API. Not published to npm yet.
