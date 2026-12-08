# HTTP fixtures

Recorded upstream responses, replayed by `undercroft-upstream` so tests never call
live APIs. Each source has a directory named after its lowercased `SourceId`, e.g.
`fixtures/police_uk/` or `fixtures/postcodes_io/`.

`UNDERCROFT_FIXTURES` picks the transport:

| Value | Network | Fixtures |
| --- | --- | --- |
| `off` (or unset) | live | untouched |
| `record` | live | every response written, any status |
| `replay` | none | every response read; a missing one fails the request |

Record by hand, never in CI, then trim each file to what the test needs.

The contract scenarios in [`scenarios/`](scenarios/README.md) are recorded,
trimmed and checked by `cargo xtask fixtures record <scenario>`.

## Keys and file names

A request's key is its method, its normalised URL and, if it has a body, the
body's SHA-256:

```
GET https://data.police.uk/api/crimes-street/all-crime?date=2026-10&lat=51.38&lng=-2.36
POST https://landregistry.data.gov.uk/landregistry/query sha256:3f1c…
```

Normalising drops the fragment and any `user:password@`, sorts the query string,
and replaces secret query values (`api_key`, `access_token`, `…key`, `…token`,
`…secret`, `…password`) with `REDACTED`. So a fixture recorded with a real key
replays in CI with none.

The file is `<method>-<host-and-path>-<first 12 hex of SHA-256(key)>.json`. On a
miss, replay fails with the key and the path it looked for: record that request.

## Format

```json
{
  "key": "GET https://api.postcodes.io/postcodes/BA11LN",
  "recorded_at": "2026-12-07T18:00:00Z",
  "request": {
    "method": "GET",
    "url": "https://api.postcodes.io/postcodes/BA11LN",
    "headers": { "authorization": "REDACTED" }
  },
  "response": {
    "status": 200,
    "headers": { "content-type": "application/json; charset=utf-8" },
    "body": { "json": { "status": 200, "result": { "…": "…" } } }
  }
}
```

- Request headers are kept for reference, with secrets (`Authorization`,
  `Cookie`, `Ocp-Apim-Subscription-Key`, any `…key` or `…token` header, and any
  value marked sensitive) replaced by `REDACTED`. They are not part of the key.
- Only `content-type`, `retry-after`, `last-modified`, `etag` and `location` are
  kept from the response. Cookies are never written. `location` is resolved
  against the response URL and normalised like a request URL, so secrets in its
  query string are redacted too.
- A JSON body is stored as JSON (`"json"`), anything else as text (`"text"`).
  Binary bodies are not supported.

## EPC fixtures

`fixtures/epc/` follows the **structure** of the EPC API's responses, as recorded
live in December 2026: the keys, nesting, nulls, paging block, error bodies and
the schema quirks (a missing `window`, a bare-number `heating_cost_current`,
text sent as `{ "value", "language" }`). The values are **not** the register's:

- The postcode is fictional (`ZZ1 1ZZ`, and `ZZ1 2ZZ` for the empty search), as
  are the town, council, constituency, address lines, certificate numbers
  (`1111-...` and `2222-...`) and UPRNs (`10000000001` to `10000000004`).
- Dates, ratings, floor areas, costs and dwelling types are changed from the
  originals, and the assessor's descriptions of the fabric are generic.

The EPC address fields are licensed for energy-efficiency purposes only and are
personal data under UK GDPR, and in a public repository a real postcode with a
real date and rating would be enough to find the certificate in the register.
`the_fixtures_hold_no_token_and_only_fictional_identifying_values` fails unless
every address line, town, postcode, council, constituency, certificate number and
UPRN, in the request and the response, is on its allow-list of made-up values. It
checks `fixtures/epc/` and the `epc/` directory of every scenario under
`fixtures/scenarios/`. The `epc-fallback` scenario's only EPC fixture is the 404 for
the made-up UPRN `999000000001`.

So a fresh `cargo xtask fixtures record` does not drop in: edit what it records
down to made-up values first, then add them to the allow-list.

The first version of these fixtures, in the history of the pull request that added
them (PR 3.2), kept the real postcode and the real dates and ratings. A squash
merge does not bring that history into `main`.
