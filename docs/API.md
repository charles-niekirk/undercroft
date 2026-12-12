# API quickstart

Undercroft takes a UK postcode, and optionally a UPRN, and returns **Catch Cards**:
findings about planning restrictions, flood risk, crime, energy performance, broadband,
price history and nearby development. Each card says how serious it is, how it matched
the property, and where its data came from.

The examples use the made-up postcode `ZZ1 1ZZ`, a made-up UPRN and made-up values.
They show the shape of a response, not real data. Postcodes of this form do not exist,
so a real server will not find them (`postcode-not-found`).

The machine-readable contract is served by the API itself: `GET /openapi.json`, and an
interactive reference at `GET /docs`. This page is the walk-through.

## Run it locally

You need Rust (stable) and Docker with Compose. [README.md](../README.md) has the
full setup.

```bash
docker compose up -d --wait
export UNDERCROFT_DATABASE_URL=postgres://undercroft:undercroft@localhost:5432/undercroft
export UNDERCROFT_REQUIRE_API_KEY=false   # local only: /v1 without keys
cargo run -p undercroft -- migrate
cargo run -p undercroft -- serve
```

The server listens on `http://localhost:8080`. It does not read a `.env` file, so
export the variables in your shell. `.env.example` lists them all.

```bash
curl http://localhost:8080/healthz
curl http://localhost:8080/readyz
```

`/healthz` answers whenever the process is up. `/readyz` also checks the database.

What you get depends on what you configure. None of this stops the server starting:

- **No database.** Reports still work with an in-memory cache, but the sources that read
  bulk datasets (`RADON` and `DEPRIVATION`) answer `UNAVAILABLE` / `NOT_CONFIGURED`. A
  `?uprn=` report cannot be checked against OS Open UPRN, so it falls back to the
  postcode's centre, with `precision_note.reason` of `UPRN_LOOKUP_UNAVAILABLE`.
- **No bulk datasets loaded.** `cargo run -p undercroft -- ingest <name>` loads one.
  The names are `os-open-uprn`, `onsud`, `radon`, `police-archive`, `imd` and `wimd`.
  OS Open UPRN and ONSUD are large (about 8.5 GB loaded), and are what make a `?uprn=`
  report building-level.
- **No `UNDERCROFT_EPC_TOKEN` or `UNDERCROFT_OFCOM_KEY`.** The EPC and broadband
  sources answer `NOT_CONFIGURED`.
- **PlanIt and the London Planning Datahub** are off unless `UNDERCROFT_ENABLE_PLANIT`
  or `UNDERCROFT_ENABLE_LONDON_DATAHUB` is `true`. Read
  [DATA-LICENCES.md](DATA-LICENCES.md) before switching either on.

## Authentication

Every `/v1` request needs an API key, sent as a bearer token:

```bash
cargo run -p undercroft -- keys create --name my-app   # prints the key, once
curl -H "Authorization: Bearer uc_live_<public id>_<secret>" \
  'http://localhost:8080/v1/report?postcode=BA1%201LN'
```

- **Keys** look like `uc_live_<12 hex digits>_<64 hex digits>`. The server keeps
  only a hash, so a lost key cannot be shown again: create a new one and revoke the
  old one with `keys revoke <public id>`. `keys list` shows every key's public id,
  name, rate and dates.
- **Refusals are all the same.** A missing, malformed, unknown, wrong or revoked key
  gets one 401 `unauthorized` body, with `WWW-Authenticate: Bearer`. It never says
  which of those it was.
- **Rate limits** are per key: by default 60 requests a minute, in bursts of up to
  60 (`UNDERCROFT_API_KEY_RATE_PER_MINUTE`). `keys create --rate-per-minute <n>`
  gives one key its own rate. Over it, you get a 429 `rate-limited` with
  `Retry-After` in seconds. Wait that long before retrying.
- **Per address, too.** The public server also limits each client IP address, before
  any key is checked: by default 10 requests a second, in bursts of 20, and 20 open
  connections. Over it, you get the same 429 `rate-limited` problem, with
  `Retry-After: 1`. A client that calls from one server for many users may need the
  operator to raise it.
- **Busy server.** If too many keys are being checked at once, you may get a 503
  `overloaded` with `Retry-After: 1`. Retry after a second. A key that was
  accepted in the last few minutes is not affected.
- **Open endpoints.** `/healthz`, `/readyz`, `/openapi.json` and `/docs` never need
  a key. Neither does the operator's `/metrics`.
- **`UNDERCROFT_REQUIRE_API_KEY`.** Unset means keys are required. `false` turns
  keys and rate limits off, for local development only. `.env.example` sets it to
  `false`. Any other value stops the server starting.

## Client SDKs

[`openapi.json`](../openapi.json) at the repository root is the contract, written by
`cargo xtask openapi` from the same code the server runs. CI fails if it is out of date, so
change the API and regenerate it in one PR. Two clients are built from it, each with a
hand-written helper for the report stream and for the API key:

- [`sdks/typescript`](../sdks/typescript/README.md): openapi-typescript and openapi-fetch.
- [`sdks/kotlin`](../sdks/kotlin/README.md): OpenAPI Generator, Kotlin Multiplatform, Ktor.

The generated sources are not committed: each SDK generates them when it builds. Both keep
UPRNs as strings, and say how they treat enum values the API may add later.

## `GET /v1/report`

The report for one property.

```bash
curl 'http://localhost:8080/v1/report?postcode=ZZ1%201ZZ'
curl 'http://localhost:8080/v1/report?postcode=ZZ1%201ZZ&uprn=900000000001'
```

| Parameter | Required | Meaning |
| --- | --- | --- |
| `postcode` | yes | A UK postcode, in any case and with or without the space. |
| `uprn` | no | A UPRN from the address picker below. |

Without a `uprn`, the report is for the postcode's centre (`precision` is
`POSTCODE_CENTROID_ONLY`). With one that the ONS UPRN Directory places in that postcode
and OS Open UPRN has a point for, it is for that building (`BUILDING_UPRN`). Otherwise
the report falls back to the postcode's centre, and `precision_note` says why. A UPRN is
also what the EPC and price paid cards need to match the property.

The response is `200` even when some sources fail. Only a postcode that cannot be
geocoded fails the request. The whole report is ready within the engine's deadline
(6 seconds by default), and a source that has not answered by then becomes an
`UNAVAILABLE` / `TIMEOUT` card.

An abridged, made-up response:

```json
{
  "query": { "postcode": "ZZ1 1ZZ" },
  "coordinates": {
    "wgs84": { "latitude": 51.5, "longitude": -1.5 },
    "bng": { "easting": 400000.0, "northing": 180000.0 }
  },
  "precision": "POSTCODE_CENTROID_ONLY",
  "jurisdiction": {
    "country": "ENGLAND",
    "unsupported_sources": ["NRW_FLOOD", "SEPA_FLOOD"]
  },
  "summary": { "red": 0, "amber": 1, "info": 0, "clear": 1, "unavailable": 1 },
  "cards": [
    {
      "id": "environment.noise",
      "category": "ENVIRONMENT",
      "title": "High modelled road noise",
      "severity": "AMBER",
      "summary": "Within 50 m of this postcode's centre, road noise is modelled at up to 66.0 dB Lden, in a spot 30 m away. Levels of 65 dB or more are rated amber.",
      "caveats": [
        "Matched at this postcode's centre, not at the property itself. A postcode can straddle a boundary, so check the property's own address."
      ],
      "details": {},
      "provenance": {
        "source_id": "DEFRA_NOISE",
        "source_dataset": "Defra strategic noise mapping, England round 4: road and rail Lden",
        "source_url": "https://www.gov.uk/government/publications/strategic-noise-mapping-2022",
        "licence": "OGL-UK-3.0",
        "match_type": "PROXIMITY_METRES",
        "distance_metres": 30.0,
        "retrieved_at": "2026-12-11T09:30:00Z",
        "data_as_of": "2023-12-08",
        "cached": false,
        "stale": false
      }
    },
    {
      "id": "ground.radon",
      "category": "GROUND",
      "title": "Radon potential",
      "severity": "UNAVAILABLE",
      "unavailable_reason": "NOT_CONFIGURED",
      "summary": "This service is not set up to use this source, so this check was not made.",
      "caveats": [],
      "provenance": {
        "source_id": "RADON",
        "source_dataset": "BGS/UKHSA Indicative Atlas of Radon in Great Britain (1 km grid, v3)",
        "source_url": "https://www.bgs.ac.uk/datasets/radon-data-indicative-atlas-of-radon/",
        "licence": "OGL-UK-3.0",
        "cached": false,
        "stale": false
      }
    }
  ],
  "attributions": [
    {
      "text": "© Department for Environment, Food & Rural Affairs copyright and/or database right 2023. All rights reserved.",
      "url": "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/"
    }
  ],
  "generated_at": "2026-12-11T09:30:01Z"
}
```

Real responses have one card per source check (about 20), a longer `details` object on
most cards, and `jurisdiction.banner_message` for Wales, Scotland and Northern Ireland.
Treat the field list above as the shape and `GET /openapi.json` as the definition.

Reports are kept in memory for the shortest TTL of the sources used, at most an hour.
A cached report keeps its `generated_at`, and its cards come back with `cached: true`.

## `GET /v1/report/stream`

The same report as `GET /v1/report`, sent as
[Server-Sent Events](https://html.spec.whatwg.org/multipage/server-sent-events.html), so a
client can show each card as soon as its source has answered.

```bash
curl -N -H "Authorization: Bearer $KEY" \
  'http://localhost:8080/v1/report/stream?postcode=ZZ1%201ZZ'
```

It takes the same `postcode` and `uprn` parameters, and is built by the same engine, with
the same sources, deadline and report cache. A made-up, abridged stream:

```text
event: card
data: {"id":"environment.noise","category":"ENVIRONMENT","severity":"AMBER",...}

:

event: card
data: {"id":"ground.radon","category":"GROUND","severity":"UNAVAILABLE","unavailable_reason":"NOT_CONFIGURED",...}

event: summary
data: {"query":{"postcode":"ZZ1 1ZZ"},"generated_at":"2026-12-11T09:30:01Z","precision":"POSTCODE_CENTROID_ONLY",...,"summary":{"red":0,"amber":1,"info":0,"clear":0,"unavailable":1},"attributions":[...],"card_ids":["environment.noise","ground.radon"]}
```

- **`card` events** carry one Catch Card each, as soon as its source has finished. A source
  that does not cover the property, or that is still running at the deadline, has its
  `UNAVAILABLE` card sent after the others, still before the summary.
- **Cards replace by `id`.** Two sources can, through a fault, send cards with one id. When
  that happens the card the report keeps is sent again, so keep the last card sent for
  each id.
- **The `summary` event** comes last, and the stream then ends. It holds everything in the
  report but the cards: the query, `generated_at`, precision, coordinates, jurisdiction,
  the counts, the attributions, and `card_ids`, the cards' ids in the report's order (`RED`
  first). With the cards it adds up to exactly what `GET /v1/report` returns.
- **A stream that ends without a `summary` is a failed report.** If the report fails after
  the stream has started (it should not), an `error` event, whose data is a problem+json
  object, is sent in place of the summary and the stream ends. A connection that drops
  before either is a failed report too: discard the cards and ask again.
- **Comment lines** (`:`) keep the connection open while sources run. Ignore them.
- **No buffering.** The response carries `X-Accel-Buffering: no`, so nginx and proxies
  that honour it pass each event on at once. Behind another proxy, turn off response
  buffering for this route.
- **Cached reports** are sent at once, cards in the report's order. A streamed report is
  cached by the same rules as `GET /v1/report`, so either endpoint can serve it next.
- **Errors before the stream** are ordinary problem+json responses with the same status as
  `GET /v1/report`: an invalid or unknown postcode never starts a stream.
- **One stream is one request** against your key's rate limit.
- **Leaving early** cancels the report's own work. Upstream fetches that other reports share
  carry on.

Browsers' `EventSource` cannot send an `Authorization` header, so use `fetch` and read the
body as a stream, or call this from your own server.

## Saved reports

A saved report is a snapshot of a report, kept for a while to share or export.

### `POST /v1/reports`

Builds the report for a property, as `GET /v1/report` would (a cached one if there is
one), and saves it.

```bash
curl -X POST -H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' \
  -d '{"postcode": "ZZ1 1ZZ", "uprn": "900000000001"}' \
  http://localhost:8080/v1/reports
```

The body takes `postcode`, and optionally `uprn`, as strings. The answer is `201 Created`,
with a `Location` header:

```json
{
  "id": "rpt_0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a6978",
  "saved_at": "2026-12-11T09:30:01Z",
  "expires_at": "2026-12-25T09:30:00Z",
  "report": { "query": { "postcode": "ZZ1 1ZZ", "uprn": "900000000001" }, "cards": [ ... ] }
}
```

### `GET /v1/reports/{id}`

```bash
curl -H "Authorization: Bearer $KEY" \
  http://localhost:8080/v1/reports/rpt_0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a6978
```

Returns the same object, with the report exactly as it was saved: its `generated_at`, and
each card's `retrieved_at`, `data_as_of` and `cached` and `stale` flags, as they were then.

- **The id is the key to the report.** It is random (192 bits), and says nothing about the
  property. Share it only with whoever should see the report. The server keeps only a hash
  of it, so a lost id cannot be recovered.
- **Both calls need an API key.** Any live key can fetch any saved report, not just the key
  that saved it, so an app can share a report between its own users. Saved reports are
  never public: they hold licensed data that must be shown with its attributions, and EPC
  data, which is personal data.
- **Expiry.** A saved report expires 30 days after it is saved at most. Some sources' terms
  limit how long their data may be kept, and a saved report keeps it no longer than the
  server's cache would: Ofcom's broadband data for 14 days, and EPC data for 30 days, from
  when each was fetched. When a report holds such data, it expires when the first of it
  must go, even if that is sooner. `expires_at` says when; the example above holds
  broadband data fetched as it was saved.
- **Too close to expiry to save.** If the report's cached data is so near its limit that
  the snapshot would have less than an hour to live, it is not saved: `503
  report-expiring`, with `Retry-After` giving the seconds until that data runs out. Retry
  then, and the report is built with freshly fetched data.
- **After expiry** the report is gone: `404 saved-report-not-found`, the same answer as for
  an id that never existed. Expired reports are deleted from the database within the hour.
- Both responses are sent `Cache-Control: private, no-store`, so no cache keeps a copy past
  its expiry. Save a new report to keep one longer.
- **A cap per key.** Each API key may hold up to 1,000 saved reports that have not yet
  expired (the server's `UNDERCROFT_SAVED_REPORTS_PER_KEY`). A save past that is refused
  with `429 saved-report-limit`, and `Retry-After` gives the seconds until enough of the
  key's saved reports have expired for one more. Reports saved by other keys do not
  count, and expired ones stop counting at once. A server run without keys
  (`UNDERCROFT_REQUIRE_API_KEY=false`) has no cap.

## `GET /v1/postcodes/{postcode}/addresses`

The buildings in a postcode, to choose one and get its UPRN for `/v1/report`.

```bash
curl 'http://localhost:8080/v1/postcodes/ZZ1%201ZZ/addresses'
```

It merges two lists:

- **The EPC register** (England and Wales): the latest certificate per address, with the
  address lines, its energy band and `uprn_confidence`.
- **ONSUD** (Great Britain): every UPRN in the postcode, with no address text.

An abridged, made-up response:

```json
{
  "postcode": "ZZ1 1ZZ",
  "country": "ENGLAND",
  "centre": { "wgs84": { "latitude": 51.5, "longitude": -1.5 } },
  "addresses": [
    {
      "uprn": "900000000001",
      "address": ["Flat 1", "1 Example Street"],
      "energy_band": "C",
      "uprn_confidence": "ASSESSOR",
      "coordinates": { "wgs84": { "latitude": 51.50004, "longitude": -1.50002 } },
      "precision": "BUILDING_UPRN"
    },
    {
      "uprn": "900000000002",
      "precision": "BUILDING_UPRN"
    }
  ],
  "sources": [
    { "source": "EPC" },
    { "source": "ONSUD" }
  ],
  "attributions": [ { "text": "Contains public sector information licensed under the Open Government Licence v3.0.", "url": "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/" } ],
  "address_notice": { "title": "...", "text": "This data contains address data ...", "url": "..." }
}
```

- `uprn_confidence` says how far to trust the register's UPRN for that address:
  `ASSESSOR` (entered by the assessor), `LOWER` (address-matched, or shared with another
  address), or `UNKNOWN`. A UPRN can be absent for an EPC address the register has none for.
- A source that did not answer is listed in `sources` with its `unavailable_reason`, and
  the other list is still returned.
- **Show `address_notice` with the addresses.** The EPC register's licence asks for a
  copy of its notice to go with any address data that is shared. The response is
  `Cache-Control: no-store`. See [DATA-LICENCES.md](DATA-LICENCES.md).

## `GET /v1/sources`

Every upstream source Undercroft uses, with the nations it covers, how long its data is
cached, its licence and the attributions it requires.

```bash
curl http://localhost:8080/v1/sources
```

The response is `{"sources": [...]}`. The geocoder, `POSTCODES_IO`, is listed first, then
the fan-out sources in registration order. An abridged response, with illustrative
values:

```json
{
  "sources": [
    {
      "id": "POSTCODES_IO",
      "name": "postcodes.io",
      "coverage": ["ENGLAND", "WALES", "SCOTLAND", "NORTHERN_IRELAND"],
      "ttl_seconds": 2592000,
      "licence": "OGL-UK-3.0",
      "url": "https://postcodes.io/",
      "attributions": [ { "text": "Contains OS data © Crown copyright and database right 2026. ...", "url": "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/" } ],
      "circuit": "CLOSED"
    },
    {
      "id": "DEFRA_NOISE",
      "name": "Defra noise mapping",
      "coverage": ["ENGLAND"],
      "ttl_seconds": 7776000,
      "licence": "OGL-UK-3.0",
      "url": "https://www.gov.uk/government/publications/strategic-noise-mapping-2022",
      "attributions": [ { "text": "© Department for Environment, Food & Rural Affairs copyright and/or database right 2023. All rights reserved.", "url": "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/" } ],
      "circuit": "CLOSED"
    }
  ]
}
```

`circuit` is where the source's circuit breaker is now. It is absent for a source that
reads a bulk dataset and calls no upstream.

## Reading a Catch Card

A card is one finding about one thing.

| Field | What it tells you |
| --- | --- |
| `id` | A stable id such as `flood.rivers-sea`. Use it to find a card, not the title. |
| `category` | `RENOVATION_RESTRICTIONS`, `FLOOD_RISK`, `GROUND`, `ENVIRONMENT`, `NEIGHBOURHOOD`, `RUNNING_COSTS`, `CONNECTIVITY`, `PRICE_HISTORY` or `NEARBY_DEVELOPMENT`. |
| `title`, `summary` | Plain-English wording. They name the match, such as "this postcode's centre", never "your home". |
| `severity` | See below. |
| `caveats` | What the finding does not tell you. Read them: they carry the open-data caveat and the limits of the match. |
| `details` | Structured data for the card, which differs by card. |
| `geometry` | Only on cards that matched a feature: the matched feature as GeoJSON in WGS84, for drawing on a map. |
| `provenance` | Where it came from and how it matched. |
| `unavailable_reason` | Only on `UNAVAILABLE` cards. |

### Severity

| Severity | Meaning |
| --- | --- |
| `RED` | The strongest adverse finding, for example Flood Zone 3, a listed building, or modelled road or rail noise of 75 dB or more. |
| `AMBER` | An adverse finding of a lesser kind, for example a conservation area, Flood Zone 2, or modelled noise of 65 dB or more. |
| `INFO` | Context with no adverse threshold. |
| `CLEAR` | The source answered and nothing adverse matched. **Never an all-clear:** see below. |
| `UNAVAILABLE` | The check was not made, or could not be made. It says nothing about the property. |

Each source sets its own thresholds. [ARCHITECTURE.md](ARCHITECTURE.md) summarises them under "Severity rules (baseline)", and these examples are taken from it.

### The open-data caveat

Absence of data is not absence of risk. A `CLEAR` card always carries this caveat:

> None recorded in national open data; verify with the local council.

Many national datasets are incomplete, and some depend on what each council supplies. A
`CLEAR` means "nothing recorded in what was checked", and its other caveats say what was
checked. Clients should show the caveats with the card, not only the colour.

### Provenance

Every card, including an `UNAVAILABLE` one, names its source, so you can always check it.

| Field | Meaning |
| --- | --- |
| `source_id`, `source_dataset`, `source_url` | The source, the dataset, and where to check it. |
| `licence` | A short licence name. `OGL-UK-3.0` is the Open Government Licence v3.0. |
| `match_type` | How the finding was tied to the property: `CONTAINED_IN_POLYGON`, `PROXIMITY_METRES`, `POSTCODE_MATCH`, `UPRN_MATCH`, `AREA_STATISTIC` (a statistic for the small area, LSOA, the property is in) or `ADDRESS_MATCH` (weaker than a UPRN match). Absent on `UNAVAILABLE` cards. |
| `distance_metres` | For a proximity match, how far away the feature is. |
| `retrieved_at` | When Undercroft read the data. For a cached read, when it was first fetched. |
| `data_as_of` | The date the data itself describes, where it has one (a crime month, a dataset release). |
| `cached` | The result was served from cache, not fetched for this report. |
| `stale` | The result is past its cache lifetime and was served only because the upstream failed. A stale result is always cached. |

### Precision

A report at `POSTCODE_CENTROID_ONLY` matches against the postcode's centre. A postcode
can cover many buildings and straddle boundaries, so such cards say so in their caveats.
Pick an address and pass its `uprn` for `BUILDING_UPRN`. If a UPRN was passed but the
report is still at the centre, `precision_note.reason` is one of `UPRN_NOT_FOUND`,
`UPRN_NOT_IN_POSTCODE`, `OUTSIDE_GREAT_BRITAIN` or `UPRN_LOOKUP_UNAVAILABLE`, with a
sentence to show.

### Unavailable cards

Partial failure is normal. A source that fails, is slow, or is not set up becomes one
`UNAVAILABLE` card with a reason, and the report still returns `200`.

| `unavailable_reason` | Meaning |
| --- | --- |
| `UPSTREAM_ERROR` | The upstream failed, errored, or sent something that could not be read. |
| `TIMEOUT` | The upstream did not answer within the deadline. |
| `RATE_LIMITED` | The upstream, or Undercroft's own limit for it, refused the request. |
| `OUT_OF_JURISDICTION` | The source does not cover this country. For Scotland, Wales and Northern Ireland the report's `jurisdiction` says which sources, with a banner. |
| `NOT_CONFIGURED` | This deployment lacks a key, a setting or a loaded dataset the source needs. |
| `NO_PROPERTY_MATCH` | The source has no record for this property, for example no EPC for a UPRN. This is not a clear result. |

An `UNAVAILABLE` card is never counted as clear: `summary.unavailable` counts them apart.

## Attributions

The data is licensed on condition that you credit it. The report's `attributions[]` holds
every credit owed for what the report shows: the geocoder's, and one or more per source
that produced a rated card, without repeats. **Show them wherever you show the cards.**

- Some are required by licence and some by the publisher's terms. Ofcom's, for example,
  has an acknowledgement and a disclaimer, and Ofcom's terms also ask for its logo. The
  code gives the logo's address.
- `GET /v1/sources` lists every source's attributions whether or not a report used it,
  and the address picker returns its own, with the EPC `address_notice`.
- The text, per source, is in [DATA-LICENCES.md](DATA-LICENCES.md).

## Errors

Errors are `application/problem+json`, with a stable `type` of
`urn:undercroft:problem:<slug>`:

```json
{
  "type": "urn:undercroft:problem:invalid-postcode",
  "title": "Invalid postcode",
  "status": 422,
  "detail": "..."
}
```

| Status | `type` slug | When |
| --- | --- | --- |
| 400 | `invalid-body` | `POST /v1/reports` was not sent the JSON object it takes. |
| 401 | `unauthorized` | No valid API key (see [Authentication](#authentication)). |
| 404 | `postcode-not-found` | The postcode is unknown, terminated, or has no location yet. |
| 404 | `saved-report-not-found` | No saved report has this id, or it has expired. |
| 404 | `route-not-found` | No such route. |
| 405 | `method-not-allowed` | The route does not take that method. |
| 422 | `invalid-postcode` | The postcode is not a valid UK postcode. |
| 422 | `invalid-uprn` | The `uprn` parameter is not a valid UPRN. |
| 422 | `unsupported-territory` | The postcode is in the Channel Islands or the Isle of Man. |
| 503 | `geocoder-unavailable` | The postcode lookup service is down. |
| 429 | `rate-limited` | This API key's rate limit is used up. `Retry-After` says how many seconds to wait. |
| 429 | `saved-report-limit` | `POST /v1/reports`: this API key already holds as many unexpired saved reports as it may (1,000 by default). `Retry-After` says when enough expire to save again. |
| 503 | `not-ready` | Reports are not configured, or the database is not reachable (so API keys cannot be checked, or reports saved, either). In production the edge also answers this, with `Retry-After: 5`, while the API itself is not answering (during a deploy, say). |
| 503 | `overloaded` | Too many API key checks are running. `Retry-After: 1`. |
| 503 | `report-expiring` | `POST /v1/reports`: the report holds data that may be kept for less than an hour more. `Retry-After` says when it will have been fetched afresh. |
| 504 | `timeout` | The postcode lookup (geocoder) did not answer in time, or the request as a whole ran past the server's time limit. In production the edge also answers this when the API does not answer within its own limit plus 10 s. |
| 500 | `internal` | An unexpected error. |
