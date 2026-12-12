# Architecture

## Goals

Undercroft answers one question: *what are the catches with this property that the
listing doesn't tell me?* It answers with auditable **Catch Cards** built only from
open UK data.

It is a thin **backend-for-frontend (BFF)**. Web and mobile clients only ever talk to
it. It never lets clients call government APIs directly, because it has to:

- protect API keys and honour each source's rate limits and caching terms
- normalise mixed formats: JSON, SPARQL results, WKT, OGC API Features GeoJSON and
  ArcGIS JSON
- cache in tiers, so repeated lookups don't hammer public services
- survive partial upstream failure

## Request pipeline

```
GET /v1/report?postcode=BA1 1LN[&uprn=…]
        │
        ▼
 1. Geocode ─────── postcodes.io → WGS84 + BNG coords, country, admin district, LSOA21
        │            (or, with ?uprn= in this postcode's ONSUD list, OS Open UPRN
        │             → building-level coords and LSOA; see Precision)
        ▼
 2. Jurisdiction ── country → capability map: which sources apply here
        │            (England, Wales, Scotland, Northern Ireland)
        ▼
 3. Fan-out ─────── every applicable Source runs concurrently on a JoinSet
        │            each one: cache lookup → upstream (timeout, rate limit, breaker)
        │                     → classify() → Vec<CatchCard>
        │            inapplicable sources → UNAVAILABLE / OUT_OF_JURISDICTION
        │            overall deadline (default 6 s): late sources → UNAVAILABLE / TIMEOUT
        ▼
 4. Assemble ────── order cards, count the summary, collect attributions,
                     cache the report (TTL = shortest TTL among the sources used,
                     at most 1 h; not cached while a card is stale or a source
                     failed in a way the next request may put right)
```

Stage 1 is the only blocking dependency. If geocoding fails, the request fails with a
problem+json error: 422 for an invalid postcode (`invalid-postcode`) or one in the
Channel Islands or the Isle of Man (`unsupported-territory`), 404 for an unknown or
terminated one, 503 (`geocoder-unavailable`) if postcodes.io itself is down, and 504
if it does not answer in time. Every later failure is per-source and shows up
as a card.

## Crates

See the crate map in [CLAUDE.md](../CLAUDE.md#crate-map). The key design choices:

- **`undercroft-core` has no I/O.** It owns the public contract (serde + `utoipa`), so
  generated client SDKs and snapshot tests lock the API shape.
- **One module per source**, each owning its client, raw model and classifier. Source
  PRs can then run in parallel with very little overlap. Classifiers are pure
  functions, tested exhaustively without HTTP.
- **`undercroft-upstream` is the only HTTP egress.** It applies the User-Agent,
  timeouts, the retry budget, token buckets, the circuit breaker and fixture
  record/replay in one place. Bulk files for `undercroft-ingest` go through its
  `Downloader`, which streams them to disk with the same User-Agent.
- **`undercroft-cache`** keeps decoded upstream payloads, not cards, so classifier
  changes take effect without refetching.
  - **L1:** `moka`, in-process, bounded by bytes (each payload weighed as its JSON
    length), so a few large payloads cannot crowd out memory the way an entry count
    would let them.
  - **L2:** Postgres `cache_entries`, shared across instances, which survives
    restarts.
  - **Stale-if-error:** an expired entry is still served, flagged
    `provenance.stale = true`, when the upstream fetch fails.
- **`undercroft-ingest`** loads bulk open datasets into PostGIS. These are datasets
  that are too large or too slow to query live, or that are only published as bulk
  files.
  - **Loaded:** OS Open UPRN and ONSUD (3.1), the BGS radon atlas (4.2), and the
    police archive, IMD 2025 and WIMD 2025 (4.3).
  - **How:** `undercroft ingest <dataset>` asks the publisher for the current
    release, downloads it into the data directory and checks its size and MD5. The
    rows are read straight out of the zip (or a plain CSV or ODS file) and checked,
    then `COPY`ed into a staging table, which gets its indexes and is swapped in with
    an atomic rename. A dataset's derived tables (the police archive's area months
    and LSOA baselines) are built from the staging table and swapped in with it.
  - **One transaction:** the load runs in a single transaction under a per-table
    advisory lock, so readers see the old table until the swap commits, and a
    failure anywhere rolls back and leaves the old table in place.
  - **`datasets` table:** records each dataset's live version, licence, attribution,
    load time and row count, written in the swap's transaction. Rerunning a release
    that is already live does nothing unless `--force` is given.
  - **Guards:** without `--force`, a release older than the live one is refused,
    and so is one with fewer rows than the dataset's threshold allows (90% of the
    live `row_count` for both UPRN datasets), so a truncated or partial release is
    never swapped in. ONSUD also needs all 11 regional files.
  - **Short swap:** the swap takes its exclusive lock with a 5 s `lock_timeout`,
    retried 3 times, so a long-running reader cannot queue every other reader
    behind it. If it never gets the lock the load fails and the old table stays.
  - **Downloads:** one run per dataset at a time, by a lock on
    `<data_dir>/<dataset>/.ingest.lock` taken before the download. A body larger
    than the publisher's stated size is abandoned, a partial download is never
    left behind, and older downloads are deleted after a successful load.
  - **Lookups:** `uprn_point(uprn)` and `postcode_uprns(postcode)` read the loaded
    tables, and report `NotLoaded` until the first load.

## Domain model

The JSON contract follows the handoff's `PropertyReport`, with these additions:

| Addition | Why |
| --- | --- |
| `Severity::INFO` | Context that isn't a risk: price history, deprivation, crime below its baselines. |
| `unavailable_reason`: `UPSTREAM_ERROR`, `TIMEOUT`, `RATE_LIMITED`, `OUT_OF_JURISDICTION`, `NOT_CONFIGURED`, `NO_PROPERTY_MATCH` | "Scotland isn't covered" and "the police API is down" mean different things to a buyer. |
| `provenance.stale` | The card came from cache after an upstream failure. |
| `provenance.data_as_of` | The data's own date (crime month, dataset release), as distinct from `retrieved_at`. |
| `provenance.licence`, `provenance.source_url` | Every card can be checked and cited. |
| `match_type: AREA_STATISTIC` | For LSOA-level statistics such as IMD and crime baselines. |
| `match_type: ADDRESS_MATCH` | A record matched on its address (house number or name, and flat), as Price Paid Data is: weaker than a UPRN match, so used only when unambiguous. |
| Top-level `attributions[]` | Required attribution strings (OGL, Ofcom, OS, Royal Mail), de-duplicated across cards. |
| `Category`: `GROUND`, `ENVIRONMENT`, `PRICE_HISTORY` | Coal mining, radon, landfill and noise, plus price history. |

### Precision

- `BUILDING_UPRN`: coordinates come from OS Open UPRN for a chosen UPRN, in Great
  Britain only.
- `POSTCODE_CENTROID_ONLY`: coordinates come from postcodes.io. Every card's summary
  wording must stay true when the point is only a postcode centroid. For example,
  write "this postcode's centre is inside…", not "your home is inside…".

With `?uprn=` (PR 3.3, `undercroft-api/src/uprn.rs`) the report is at building
precision only when ONSUD lists the UPRN under the requested postcode **and** OS Open
UPRN has a point for it. The building's point then replaces the centroid for every
source, and its LSOA (from ONSUD) replaces the postcode's. Otherwise the report is
still returned, at `POSTCODE_CENTROID_ONLY`, with a `precision_note` whose `reason`
says why:

| `reason` | When |
| --- | --- |
| `UPRN_NOT_FOUND` | ONSUD lists the UPRN in this postcode but OS Open UPRN has no point for it, or neither dataset knows the UPRN. |
| `UPRN_NOT_IN_POSTCODE` | ONSUD lists the UPRN under another postcode, or does not list it. |
| `OUTSIDE_GREAT_BRITAIN` | Northern Ireland: neither dataset covers it. |
| `UPRN_LOOKUP_UNAVAILABLE` | No database, the datasets are not loaded (or a load has no `datasets` row, so no attribution), or the lookup failed or timed out. Only the no-database case is cached: a load can land, or the database recover, at any time. |

A mismatch is a fallback, not a 422: ONSUD's postcodes trail Code-Point Open by a
release or more, and the address picker offers address-matched EPC UPRNs that ONSUD
may place elsewhere, so a 422 would refuse reports the user can still use. The note
appears only when a UPRN was asked for. Scotland gets building precision like
England and Wales (both datasets cover GB); only its EPC lookups are missing.

The EPC cards (`epc.certificate` and the energy and fabric catches drawn from the same
certificate) need a UPRN, so a report without one carries `epc.certificate` as `UNAVAILABLE` / `NO_PROPERTY_MATCH`, as does a UPRN with no certificate
(contract scenario 4). When a UPRN was asked for but not used, its summary says why,
in step with the `precision_note`, instead of asking the user to choose an address.

### Address picker

`GET /v1/postcodes/{postcode}/addresses` (PR 3.3, `undercroft-api/src/addresses.rs`)
lists the addresses to choose a UPRN from. It merges two lists:

- **EPC** (England and Wales): the latest certificate per address, with its band and
  `uprn_confidence` (`ASSESSOR`, `LOWER` for an address-matched or shared UPRN,
  `UNKNOWN`). It reads through the engine's cache with the EPC TTL (30 days) and
  shares the report's `Epc` instance and rate limit.
- **Keeping out of reports' way.** Saying where a UPRN came from takes a read of the
  full certificate. A listing reads at most 30 certificates, 4 at a time, starts none
  after its deadline (less the engine's grace), and keeps the ones that finished. An
  uncached read also takes a token from the picker's share of the register's rate
  limit (`epc::PICKER_BUDGET`: 2 a second, bursts of 10, shared by every picker),
  and without one is skipped. So pickers can never take more than a fifth of the
  client's burst of 50 or an eighth of its rate, and a report's EPC lookup always finds
  room. A cold postcode fills in over a few listings. The `UNKNOWN`s not checked this
  time are counted, by cause (`failed`, `rate_limited`, `out_of_time`, `over_limit`),
  in the register's `sources[]` entry (`uprn_confidence_unchecked`).
- **ONSUD** (Great Britain): every UPRN in the postcode, without address text.

An entry gets coordinates (and `BUILDING_UPRN`) only when its UPRN is in this
postcode's ONSUD list with an OS Open UPRN point. `sources[]` says which list was
missing and why. When an EPC address is listed, the response carries the EPC
attributions and the full Ordnance Survey / Royal Mail notice (`address_notice`),
which the EPC licence asks to accompany shared address data. The response is
`Cache-Control: no-store`.

### Price paid matching

Price Paid Data has no UPRN, so at building precision the price paid source
(PR 3.6, `undercroft-sources/src/price_paid/`) reads the address on the EPC
registered for the UPRN (through EPC's own cache entry, never shown) and matches
the postcode's sales on SAON, PAON and street. Using the EPC address this way is
outside the EPC licence's energy-efficiency purposes, by the owner's decision of
2026-12-08 (see `docs/SOURCES.md`). The rule is strict:

1. Every word of the sale's flat and house number or name is in the address, in
   order and whole (`2` is not `2A` or `12`).
2. When the sale has a street, its words are in the rest of the address whole,
   in order and together (`HIGH STREET` is not in "High Wycombe", and "Park
   Road" is not `PARK ROAD EAST`).
3. Nothing else in the address (another number, a flat, a building name) is
   missing from the sale's locality, town, district or county.

`FLAT` and `APARTMENT` are dropped from the SAON and PAON but still mark a flat,
so "The Flat, 2 Mill Street" never matches the house at 2 Mill Street. When no
sale matches, sales at two addresses match, or the address is unknown, the card
shows the postcode's sales and says why. Only the property's own sales raise its
catches, and their caveat says sales under another form of the address may be
missing.

### Coordinates

postcodes.io and OS Open UPRN both supply WGS84 and British National Grid
(EPSG:27700) coordinates for Great Britain, so Undercroft never converts between them
in Rust. That conversion needs the OSTN15 grid to be accurate. If a conversion is ever
needed, it is done in PostGIS (`ST_Transform`). Distances are geodesic metres on WGS84.

For Northern Ireland postcodes.io gives Irish Grid eastings and northings, not BNG, so
`Coordinates.bng` is left empty there and only WGS84 is used.

## Severity rules (baseline)

Each source PR implements and unit-tests its own rules. The roadmap entries give
exact thresholds; the summary is:

- **RED**
  - Flood: Flood Zone 3, a NaFRA2 High risk band (rivers and sea or surface water),
    or an active flood warning (severity 1–2).
  - Planning: the property is listed, or it is inside an Article 4 direction area.
  - Energy: uninsulated solid walls with EPC E/F/G.
  - Broadband: no superfast broadband.
  - Noise: modelled road or rail Lden of 75 dB or more (4.5).
- **AMBER**
  - Planning: conservation area, green belt, world heritage site, TPO zone, a listed
    building within 30 m, or brownfield land within 250 m.
  - Flood: Flood Zone 2, a NaFRA2 Medium band, or an active flood alert.
  - Energy: EPC D, or a certificate older than 10 years.
  - Nearby development: a major application within 250 m.
  - Crime: the property's LSOA is in the national top tenth of LSOAs with complete
    police data for the archive's latest 12 months, or its crimes rose by more than
    25% on the 12 months before (both years complete, at least 50 the year before).
    An LSOA with a force gap is not ranked, but its count is a lower bound, so it is
    still AMBER if that reaches the top tenth (4.3).
  - Other: leasehold, a quick resale at an uplift, coal high-risk area, radon ≥ 10%,
    landfill nearby, modelled road or rail noise ≥ 65 dB (4.5).
- **INFO:** context with no adverse threshold.
- **CLEAR:** the source answered and nothing adverse matched. It always carries the
  open-data caveat.
- **UNAVAILABLE:** always with an `unavailable_reason`.

## Jurisdictions

| Source | England | Wales | Scotland | NI |
| --- | --- | --- | --- | --- |
| postcodes.io | ✓ | ✓ | ✓ | ✓ |
| planning.data.gov.uk | ✓ | ✗ | ✗ | ✗ |
| EA flood (live, zones, NaFRA2) | ✓ | ✗ | ✗ | ✗ |
| NRW flood risk (rivers, sea, surface water) | ✗ | ✓ | ✗ | ✗ |
| SEPA flood maps (rivers, sea, surface water) | ✗ | ✗ | ✓ | ✗ |
| data.police.uk | ✓ | ✓ | ✗ | ✓ |
| EPC | ✓ | ✓ | ✗ (separate register; never scraped) | ✗ |
| OS Open UPRN / ONSUD | ✓ | ✓ | ✓ | ✗ (GB only) |
| Ofcom broadband | ✓ | ✓ | ✓ | ✓ |
| HMLR Price Paid | ✓ | ✓ | ✗ | ✗ |
| PlanIt | ✓ | ✓ | ✓ | partial |
| IMD | 2025 | WIMD 2025 | (SIMD, later) | (NIMDM, later) |

When a source doesn't cover the country, the report shows an `UNAVAILABLE` /
`OUT_OF_JURISDICTION` card. The `jurisdiction.banner_message` explains coverage for
Wales, Scotland and NI.

## API keys

Clients send `Authorization: Bearer <key>` on every `/v1` request (PR 5.1,
`undercroft-api/src/auth.rs` and `keys.rs`). `/healthz`, `/readyz`,
`/openapi.json` and `/docs` never need a key.

- **Keys** read `uc_live_<public id>_<secret>`: 12 hex digits (48 bits) and 64 hex
  digits (256 bits), both from the OS CSPRNG. `undercroft keys create --name <name>`
  prints the full key once. The `api_keys` table keeps the public id in clear and
  only an Argon2id hash (19 MiB, 2 passes) of the secret. In memory the secret
  is zeroed when dropped. `keys list` shows ids, names, rates and dates;
  `keys revoke <public id>` revokes.
- **Checking a key** is one indexed lookup by public id, then one Argon2id check,
  run off the async runtime on at most half the CPUs at a time. After a key
  passes, the SHA-256 of its secret is kept in memory for ten minutes and
  compared in constant time, so a busy client does not pay Argon2id on every
  request. Revocation is read from the table on every request, so it takes
  effect at once.
- **Under load** a request that cannot start its Argon2id check within 250 ms
  gets a 503 `overloaded` with `Retry-After: 1` instead of queueing. Keys
  verified in the last ten minutes need no check, so they keep working.
- **Refusals look alike.** Missing, malformed, unknown, wrong and revoked keys
  all get the same 401 `unauthorized` body, and an unknown public id is checked
  against a dummy hash, so neither the body nor the timing says whether a key
  exists. If the database is unset or failing, keys cannot be checked, so `/v1`
  answers 503 `not-ready`: it fails closed.
- **Rate limits** are per key, not per IP. Each authenticated key gets a
  `governor` token bucket (in a moka map of up to 10,000 keys, keyed by row id
  and rate) at its own `rate_per_minute` (`keys create --rate-per-minute`), or
  else `UNDERCROFT_API_KEY_RATE_PER_MINUTE` (default 60), in bursts of the same
  size. A refused request spends no quota. Over the limit is a 429
  `rate-limited` with `Retry-After`. Buckets idle for ten minutes are dropped;
  they would have refilled anyway.
- **Residual risk.** Nothing limits a request before its key is checked, so
  anyone can send well-formed junk keys. Each one costs a database lookup and
  an Argon2id check. The cap on concurrent checks keeps half the cores free,
  and the 250 ms wait turns a flood into fast 503s rather than a queue. But
  while a flood lasts, keys that are not recently verified are refused too.
  Per-IP limits belong at the edge, in front of the server: in production,
  nginx's `limit_req` and `limit_conn` (5.5, docs/RUNBOOK.md).
- **Not logged.** Keys appear only in the `Authorization` header, which is
  marked sensitive, and the request log records the method, path and request ID
  only.
- **Open mode.** `UNDERCROFT_REQUIRE_API_KEY=false` turns all of this off for
  local development (`.env.example` sets it). Unset means `true`, so a
  deployment that forgets the variable is closed; any value other than `true`
  or `false` stops the server starting.

## Streaming and saved reports

### `GET /v1/report/stream`

The stream (PR 5.3, `undercroft-api/src/stream.rs`) is `/v1/report` sent as Server-Sent
Events, built the same way:

- **One run.** The query is parsed and the postcode geocoded first, so those failures are
  problem+json with `/v1/report`'s statuses. Then `Engine::run_streaming` does exactly
  what `run_until` does (same sources, stand-ins, deadline, cache rule) and hands each card
  to the stream as its source finishes: a `card` event. Out-of-jurisdiction stand-ins
  wait until every covering source has answered, since whether one is shown depends on
  them, and a source cancelled at the deadline gets its `TIMEOUT` card then. Once the report
  is assembled, any card it keeps differently from what was sent (a duplicate id, a source
  bug) is sent again, so the last card per id is the report's. A `summary` event with the
  rest of the report and its card order ends the stream. If the run panics or the summary
  cannot be written, an `error` event (a problem+json `internal`) ends it instead: a stream
  without a `summary` is a failed report.
- **One cache.** A report in the report cache streams at once. A streamed report is kept by
  the same code as `/v1/report`'s (`Reports::keep`): the same TTL, the same
  `mark_incomplete` and transient-reason rules, and nothing when a UPRN lookup failed.
- **Disconnects.** The fan-out runs on its own task in the request's `http` span, so
  `source.run` spans still nest under it. Dropping the stream aborts that task, which
  cancels the report's own sources, as dropping a `/v1/report` request does. Their upstream
  fetches are cache flights, detached from every caller, so a report sharing one still gets
  it.
- **Keep-alive.** A comment every 3 s (`DEFAULT_STREAM_KEEP_ALIVE`) while sources run.
  Compression skips `text/event-stream`, and the response carries `X-Accel-Buffering: no`
  for nginx-style proxies, so events are not held back.
- One stream is one request to the API-key rate limit, and the `http` span records the
  route template `/v1/report/stream`, never the query.

### Saved reports

`POST /v1/reports` saves the report `/v1/report` would give for a query (cached or new);
`GET /v1/reports/{id}` returns it (`undercroft-api/src/saved.rs`, table `saved_reports`).

- **Exactly as saved.** The report's JSON is stored as `json` (text kept as written), and
  returned as stored, with each card's original `retrieved_at`, `data_as_of` and flags,
  plus `saved_at` and `expires_at`.
- **Ids** are `rpt_` and 48 hex digits: 192 bits from the OS CSPRNG, never sequential and
  never derived from the postcode or UPRN. Only the id's SHA-256 is stored, so the table
  cannot be turned back into links. A malformed, unknown or expired id gets one
  `404 saved-report-not-found`, with no other detail.
- **Keys.** Both routes are under `/v1`, so both need an API key and use its rate limit.
  Any live key can fetch any saved report: the id is the capability, which lets a client
  share a report between its own users. Snapshots are never public, because they hold
  licensed data that needs its attributions and EPC data, which is personal data.
- **Expiry is set by licence.** A snapshot is a copy of each card's data, so it may not
  outlive the strictest limit among them. The whole snapshot expires at the earliest of
  30 days after saving (`SAVED_REPORT_TTL`) and, for each card whose source's terms limit
  retention, that limit after the card's data was fetched (`retrieved_at`, or the save
  time for an `UNAVAILABLE` card). The limit is how long the cache itself keeps that
  source's data, computed in one place (`Policy::retention`: TTL plus stale window, within
  the `DEFAULT_MAX_TTLS` ceiling) and read through `Engine::retention_limit`: Ofcom 14
  days, EPC 30 days (its TTL). Only sources with a ceiling are limited. Capping the whole
  snapshot was chosen over stripping cards, so a saved report is never a partial copy of
  what was shown. See DATA-LICENCES.md.
- **Never too short.** A snapshot that would live under an hour (`MIN_SAVED_LIFETIME`),
  because a cached card is nearly at its limit, is refused before the insert with `503
  report-expiring` and a `Retry-After` for when that cache entry runs out and is fetched
  afresh. The table's `CHECK (saved_at < expires_at)` is never what refuses it.
- **Who saved it.** `saved_by` references `api_keys (id)` (`ON DELETE SET NULL`), and is
  `NULL` when keys are not required.
- **Per-key cap (5.5).** A key may hold at most `UNDERCROFT_SAVED_REPORTS_PER_KEY`
  (default 1,000) unexpired snapshots. The save counts them in its insert's transaction,
  after locking the key's `api_keys` row (`FOR UPDATE`), so concurrent saves by one key
  are serialised and cannot overshoot; other keys are not held up. Past the cap it answers
  `429 saved-report-limit`, with `Retry-After` for when enough of the key's snapshots
  expire to fit one more. Expired rows stop counting before the purge deletes them. Open
  mode records no key, so it has no cap. A report is about 10–150 kB of JSON (most of it
  matched geometry), so at the default one key can hold roughly 50–150 MB.
- **Purge.** A snapshot past `expires_at` is never served. `serve` deletes expired rows
  every hour (`saved::spawn_purge_job`, with the cache purge), so a row outlives its expiry
  by at most an hour.
- **Not logged.** Ids, postcodes, UPRNs and report bodies are not logged; the `http` span
  has the route template `/v1/reports/{id}`.

## Resilience

- Each source has its own connect and overall timeouts (typically 3–5 s). The report
  as a whole has a deadline (default 6 s). Retries only happen when there is time
  left in the budget.
- A circuit breaker per source (closed → open → half-open) stops the service from
  pounding a failing upstream. While it is open, the source serves stale cache if it
  has any, and otherwise returns `UNAVAILABLE` / `UPSTREAM_ERROR` straight away.
- Token buckets per source stay below published limits, e.g. police at 3/s (its documented
  limit is 15/s, but it answers 429 from about 5/s in practice), and Ofcom at 100/min.
- Request coalescing means concurrent reports for the same postcode share one upstream
  fetch.

## Observability

Metrics and spans are recorded at the shared layers (`undercroft-upstream`,
`undercroft-cache`, the engine fan-out), never in a source module, so a new source is
covered the day it is registered. The libraries use the `metrics` and `tracing`
facades, which do nothing until the binary installs a recorder or a subscriber.

**Privacy rule.** A metric label or span attribute is one of a closed set: source id,
outcome (`ok`, or an `UnavailableReason`, or an upstream failure kind), cache tier,
cache result, circuit state, upstream host and the route template. Never a postcode,
UPRN, coordinate, URL path or query string, cache key or API key. EPC data is personal
data under UK GDPR, and a high-cardinality label also breaks Prometheus. Each layer has
a test that fails if a postcode or UPRN reaches a label or span, and an end-to-end test
checks the bytes sent to an OTLP collector.

**Prometheus** (`GET /metrics`, text format, not in the OpenAPI contract):

| Metric | Type | Labels |
| --- | --- | --- |
| `undercroft_upstream_requests_total` | counter | `source`, `outcome` |
| `undercroft_upstream_request_duration_seconds` | histogram | `source`, `outcome` |
| `undercroft_upstream_retries_total` | counter | `source` |
| `undercroft_upstream_rate_limit_wait_seconds` | histogram | `source` |
| `undercroft_circuit_state` | gauge, 1 for the current state | `source`, `state` |
| `undercroft_cache_lookups_total` | counter | `source`, `tier` (`l1`, `l2`), `result` (`hit`, `stale`, `miss`; for `l2` also `error`, a failed or timed-out read, so a database outage shows) |
| `undercroft_cache_fetches_total` | counter | `source`, `result` (`ok`, `stale`, `error`) |
| `undercroft_cache_coalesced_total` | counter | `source` |
| `undercroft_source_runs_total` | counter | `source`, `outcome` |
| `undercroft_source_duration_seconds` | histogram | `source` |
| `undercroft_reports_total`, `undercroft_report_duration_seconds` | counter, histogram | none |

The L1 hit ratio for a source is the `l1` hits over all `l1` lookups; an L2 lookup
follows an L1 miss. An upstream call whose caller gave up (a cache flight past its
maximum, a request timeout) has outcome `cancelled`. The circuit gauge is read at scrape time, because a breaker
goes from open to half-open by the clock.

**`/metrics` is unauthenticated and, by default, served on the API's public listener.
In production set `UNDERCROFT_METRICS_LISTEN` to an internal address, or turn it off
with `UNDERCROFT_METRICS_ENABLED=false`.** API-key auth (5.1) covers `/v1` only, so it
does not protect `/metrics`; anything that gates the whole API must let it through.

**Traces** are OTLP over HTTP, off unless `UNDERCROFT_OTEL_ENDPOINT` or the standard
`OTEL_EXPORTER_OTLP_ENDPOINT` is set. Export runs on its own thread, so a missing
collector delays neither startup nor requests. Only spans from this workspace are
exported, and no events, since an event's fields are free-form. The spans are `http`
(route template), `source.run` (source id) and, beneath it, `upstream.request` (source
id, host, method, status, outcome).

## Testing

- **Unit:** classifiers, geo and domain parsing, with no I/O.
- **HTTP:** `wiremock`, plus recorded fixtures replayed through `undercroft-upstream`.
- **Database:** `#[sqlx::test]` against PostGIS.
- **Contract:** the five handoff scenarios as replayed fixtures, with insta snapshots
  of the full report (2.7 and 3.3).
- **Live smoke:** a nightly workflow against real APIs that only checks schemas, and
  opens an issue on drift. It never runs on PRs.

## Out of scope (no open data)

There is no open property-level data for these, so they are documented as gaps:

- Council tax band (VOA, no API)
- Cladding and building safety
- Japanese knotweed
- Contaminated land registers (council-held only)
- Lease length and ground rent
- Subsidence (BGS GeoSure is paid)
