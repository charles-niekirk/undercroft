# Roadmap

Undercroft is built in 6 phases (0–5) of small PRs. Each entry below is one PR, with
its ID, title, suggested branch name, dependencies and scope. See
[CLAUDE.md](../CLAUDE.md) for how a PR is built, [ARCHITECTURE.md](ARCHITECTURE.md)
for the design, and [SOURCES.md](SOURCES.md) for the upstream data sources.

**How to read this file**

- **Depends on** lists the PRs that must be merged before the session starts.
  Everything else can run at the same time.
- **∥** marks a PR that can run in parallel with its siblings once its dependencies
  have merged.
- Each PR runs in its own Claude Code session, in its own worktree, using the
  session prompt in [CLAUDE.md](../CLAUDE.md#per-pr-session-prompt).
- **Model** is the model the orchestrator starts the PR's session with. Opus 5.5
  (`claude-opus-5-5`) is for design-heavy or subtle work; Sonnet 5.5
  (`claude-sonnet-5-5`) is for well-specified or repetitive work.
- **🔑** marks a PR that needs something from the maintainer first, such as an API
  key. The entry says what.
- Tick the checkbox in the PR itself, as its own commit (`docs(roadmap): tick <ID>`).
- Branch names follow `<type>/<pr-id>-<slug>`; the slug shown is a suggestion.

---

## Phase 0 — Foundation

- [x] **0.1 Create repo and planning docs** — `chore/0.1-create-repo`
  - Public repo `charles-niekirk/undercroft` with README, LICENSE-MIT, LICENSE-APACHE
    and `.gitignore`.
  - `CLAUDE.md`, `docs/ROADMAP.md` (this file), `docs/ARCHITECTURE.md` and
    `docs/SOURCES.md`.
- [x] **0.2 Workspace skeleton** — `chore/0.2-workspace`
  - Depends on: 0.1
  - Model: **Sonnet 5.5** (boilerplate)
  - Workspace `Cargo.toml` (edition 2024, resolver 3) with shared `[workspace.lints]`
    (`unsafe_code = "forbid"`, clippy pedantic where sensible) and
    `[workspace.dependencies]`.
  - Config files: `rust-toolchain.toml` (stable, rustfmt and clippy), `rustfmt.toml`,
    `clippy.toml`, and `deny.toml` (advisories, plus a licence allow-list compatible
    with MIT OR Apache-2.0).
  - Empty library crates from the crate map in CLAUDE.md, plus `xtask`.
  - `apps/undercroft` with clap subcommands. `serve` starts a minimal axum server
    whose `GET /healthz` returns `200 ok`; `ingest` is a stub.
- [x] **0.3 CI** ∥ — `ci/0.3-ci`
  - Depends on: 0.2
  - Model: **Sonnet 5.5** (boilerplate)
  - GitHub Actions on `ubuntu-latest`: `fmt --check`, clippy `-D warnings`, `test`,
    and `cargo deny --locked check`, using `Swatinem/rust-cache`.
  - A `postgis/postgis` service container, with `UNDERCROFT_DATABASE_URL` exported
    for later `sqlx::test`s.
  - Dependabot (cargo and github-actions), issue templates (bug, data-source issue),
    and a PR template matching the body format in CLAUDE.md.
- [x] **0.4 Local dev stack and container** ∥ — `chore/0.4-dev-stack`
  - Depends on: 0.2
  - Model: **Sonnet 5.5** (boilerplate)
  - `docker-compose.yml`:
    - `postgis/postgis:17-3.5` with a named volume and a healthcheck.
    - An optional `postcodes` profile running the self-hosted postcodes.io images.
  - `migrations/` directory with the `sqlx` migrate scaffold. The first migration
    enables the `postgis` extension.
  - `.env.example` lists every planned `UNDERCROFT_*` variable, without values.
  - Multi-stage `Dockerfile`: a cargo-chef build, then a distroless or Debian-slim
    runtime running as non-root.
  - README "Run locally" section.

## Phase 1 — Core platform (no live sources)

- [x] **1.1 Domain model** — `feat/1.1-domain-model`
  - Depends on: 0.2
  - Model: **Opus 5.5** (sets the public contract every later PR builds on)
  - In `undercroft-core`:
    - `PropertyReport`, `ReportQuery`, `Precision` (`BUILDING_UPRN`,
      `POSTCODE_CENTROID_ONLY`), `Coordinates` (WGS84 and BNG eastings/northings), and
      `Jurisdiction` (country, unsupported sources, banner message).
    - `CatchCard` with `Category` (`RENOVATION_RESTRICTIONS`, `NEARBY_DEVELOPMENT`,
      `FLOOD_RISK`, `RUNNING_COSTS`, `CONNECTIVITY`, `NEIGHBOURHOOD`, `GROUND`,
      `ENVIRONMENT`, `PRICE_HISTORY`) and `Severity` (`RED`, `AMBER`, `INFO`, `CLEAR`,
      `UNAVAILABLE`).
    - `UnavailableReason`: `UPSTREAM_ERROR`, `TIMEOUT`, `RATE_LIMITED`,
      `OUT_OF_JURISDICTION`, `NOT_CONFIGURED`, `NO_PROPERTY_MATCH`.
    - `Provenance`: `match_type` (`CONTAINED_IN_POLYGON`, `PROXIMITY_METRES`,
      `POSTCODE_MATCH`, `UPRN_MATCH`, `AREA_STATISTIC`), `distance_metres`,
      `source_id`, `source_dataset`, `source_url`, `retrieved_at`, `data_as_of`,
      `cached`, `stale`, `licence`.
    - `Attribution`, `SourceId`, `Summary`.
  - `Postcode` newtype (parse, normalise to `AA9A 9AA`, validate) and `Uprn` newtype
    (up to 12 digits).
  - All types derive serde (snake_case fields, SCREAMING_SNAKE enums) and
    `utoipa::ToSchema`.
  - insta JSON snapshot of an example report, matching the handoff contract plus the
    additions in ARCHITECTURE.md.
- [x] **1.2 Upstream HTTP layer** ∥ — `feat/1.2-upstream`
  - Depends on: 1.1
  - Model: **Opus 5.5** (concurrency, retry budgets, circuit breaker, record/replay)
  - `UpstreamClient` wraps `reqwest` (rustls) with a per-source `SourcePolicy`:
    - connect and overall timeouts
    - a retry budget (idempotent GETs only, jittered backoff, never past the caller's
      deadline)
    - a `governor` token bucket and a max-concurrency semaphore
    - a simple circuit breaker (closed → open → half-open)
  - User-Agent `undercroft/<version> (+https://github.com/charles-niekirk/undercroft)`.
  - Error taxonomy maps onto `UnavailableReason` (timeout, 429, 5xx, decode error).
  - Record/replay transport set by `UNDERCROFT_FIXTURES=off|record|replay`:
    - Requests are keyed by method, normalised URL and body hash.
    - Fixtures are stored as JSON under `fixtures/<source>/`.
    - Auth headers are redacted before writing.
  - Tests use wiremock: timeouts, retry budget, 429 handling, breaker transitions,
    replay hits and misses.
- [x] **1.3 Tiered cache** ∥ — `feat/1.3-cache`
  - Depends on: 1.1, 0.4
  - Model: **Opus 5.5** (coalescing and stale-if-error are subtle to get right)
  - L1 is `moka` (size-bounded, TTL).
  - L2 is the Postgres table `cache_entries(source, key, payload jsonb, fetched_at,
    expires_at, data_as_of)`, created by a migration.
  - `get_or_fetch(source, key, ttl, fetch_fn)` with:
    - request coalescing (single flight)
    - stale-if-error: serve an expired entry, marked `stale`, when the fetch fails
    - a per-source max-TTL ceiling, for Ofcom's ≤ 30 days
  - Purge job for long-expired rows. `#[sqlx::test]` coverage.
- [x] **1.4 Geo toolkit** ∥ — `feat/1.4-geo`
  - Depends on: 1.1
  - Model: **Sonnet 5.5** (well-specified, property-tested helpers)
  - WKT parsing (`wkt` and `geo` crates) and output as GeoJSON with 6 decimal places,
    simplified to a size budget.
  - Point-in-polygon, geodesic distance from a point to a geometry in metres, and
    nearest-point.
  - A circular buffer around a point, as WKT, for planning.data proximity queries.
  - Point-bbox helper for OGC API Features queries.
  - A 250 m grid bucket key for cache quantisation.
  - BNG ↔ WGS84 conversion is out of scope (see ARCHITECTURE.md).
  - Property tests on containment and distance; fixtures from real planning.data WKT.
- [x] **1.5 API skeleton** ∥ — `feat/1.5-api-skeleton`
  - Depends on: 1.1, 0.4
  - Model: **Sonnet 5.5** (standard axum scaffolding)
  - `undercroft-api` router:
    - config from env (`UNDERCROFT_*`) and a `tracing` subscriber (JSON in prod,
      pretty in dev)
    - request-ID middleware, CORS, compression, request timeout
    - RFC 9457 `application/problem+json` errors
  - Endpoints: `/healthz`, `/readyz` (checks the database), `/openapi.json`, and
    Scalar UI at `/docs`.
  - Graceful shutdown. `/v1` is mounted but empty.
  - Handler tests with `tower::ServiceExt::oneshot`.
- [x] **1.6 Report engine** — `feat/1.6-engine`
  - Depends on: 1.1, 1.2, 1.3
  - Model: **Opus 5.5** (core fan-out, deadlines and cancellation)
  - `Source` trait with:
    - `id`
    - `jurisdictions`
    - `requires` (coordinates, UPRN, or a configured key)
    - `ttl`
    - `timeout`
    - `async fetch(&ReportContext) -> SourceOutcome`
    - `classify`
  - Capability map from country × source to supported or `OUT_OF_JURISDICTION`, with
    banner messages for Wales, Scotland and NI.
  - Fan-out on a `JoinSet`, with a per-source timeout and an overall report deadline
    (default 6 s, configurable). Late sources become `TIMEOUT` cards and are
    cancelled.
  - Report assembly: card ordering (RED → UNAVAILABLE), summary counts, and
    attribution de-duplication.
  - Tests with fake sources: fast, slow (past the deadline), erroring, unconfigured,
    and out of jurisdiction. The report always completes within the deadline.

## Phase 2 — Zero-auth vertical slice

- [x] **2.1 Geocode and jurisdiction** — `feat/2.1-postcodes`
  - Depends on: 1.6
  - Model: **Sonnet 5.5** (a small, simple client)
  - **Source registry (lands first, so 2.2–2.5 can run in parallel):**
    `undercroft_sources::register(builder: EngineBuilder, …) -> EngineBuilder` adds
    every source module to the engine's builder. Each later source PR adds one line.
  - postcodes.io client:
    - `GET /postcodes/{pc}`, then `/terminated_postcodes/{pc}` on a 404 so the user
      gets a clear message.
    - Optional self-hosted base URL (`UNDERCROFT_POSTCODES_URL`).
    - 30-day TTL.
  - Produces a `ReportContext` with WGS84 and BNG coordinates, country,
    `admin_district`, `lsoa21` (`codes.lsoa21`) and `POSTCODE_CENTROID_ONLY`
    precision.
  - Do **not** surface `index_of_multiple_deprivation`; it is IMD 2019 (see
    SOURCES.md).
  - Errors: an invalid postcode gives 422 problem+json; an unknown or terminated one
    gives 404.
  - Edge cases (found in 1.1 review):
    - Check a live `BT` response. If postcodes.io gives Northern Ireland
      eastings/northings in Irish Grid rather than BNG, leave `Coordinates.bng` empty.
    - Channel Islands and Isle of Man postcodes (GY, JE, IM) aren't in `Country`.
      Answer them with a clear 422 "not supported".
- [x] **2.2 Planning constraints** ∥ — `feat/2.2-planning-constraints`
  - Depends on: 2.1, 1.6, 1.4
  - Model: **Opus 5.5** (two query shapes, buffer geometry, the richest classifier)
  - Two planning.data.gov.uk queries, run in parallel and both England-only:
    - **Containment:** one point query (`latitude`, `longitude`, repeated `dataset=`)
      over the area datasets: conservation-area, article-4-direction-area,
      green-belt, tree-preservation-zone, world-heritage-site (and its buffer-zone
      dataset, if planning.data has one), scheduled-monument, park-and-garden,
      area-of-outstanding-natural-beauty, site-of-special-scientific-interest,
      ancient-woodland.
    - **Proximity:** a `geometry=<buffer WKT>&geometry_relation=intersects` query over
      listed-building, listed-building-outline, brownfield-land and heritage-at-risk.
      Listed buildings are points, so a plain point query never matches them.
  - Classifier, following the severity rules in ARCHITECTURE.md:
    - RED: the property is listed (outline contains it, or a listed point is within
      about 10 m), or it is inside an Article 4 area.
    - AMBER: conservation area, green belt, world heritage site, a TPO zone, a listed
      building within 30 m, or brownfield land within 250 m.
    - CLEAR, with the caveat, when nothing matches.
  - Simplified GeoJSON on each card. 7-day TTL.
- [x] **2.3 Live flood warnings** ∥ — `feat/2.3-flood-live`
  - Depends on: 2.1, 1.6, 1.4
  - Model: **Sonnet 5.5** (simple endpoints plus a containment check)
  - EA flood-monitoring, England only:
    - `/id/floods?lat&long&dist=5`, with a 15-minute TTL.
    - `/id/floodAreas?lat&long&dist=2`, followed by fetching each area's polygon and
      testing whether it contains the point (7-day TTL).
  - Severity:
    - severity 1–2 active → RED
    - 3 → AMBER
    - inside a warning area with nothing active → INFO ("in a flood warning area")
  - Carries the beta-service disclaimer.
- [x] **2.4 Long-term flood risk** ∥ — `feat/2.4-flood-risk`
  - Depends on: 2.1, 1.6, 1.4
  - Model: **Opus 5.5** (OGC API Features querying with schema drift)
  - EA OGC API Features point-bbox queries, England only:
    - Flood Map for Planning Flood Zones 2 and 3 (`flood_zone`, `flood_source`)
    - NaFRA2 risk from rivers and sea (`rofrs_4band` `risk_band`)
    - NaFRA2 risk from surface water (`rofsw` `risk_band` and `confidence`)
  - Severity:
    - Flood Zone 3, or a High risk band → RED
    - Flood Zone 2, or a Medium band → AMBER
    - Low or Very low → CLEAR with the caveat
  - Every card carries the EA's "not suitable for identifying whether an individual
    property will flood" caveat.
  - 30-day TTL. Tolerate schema drift: unknown fields are ignored, and a missing key
    field becomes `UPSTREAM_ERROR`, not a panic.
- [x] **2.5 Crime** ∥ — `feat/2.5-crime`
  - Depends on: 2.1, 1.6, 1.4
  - Model: **Sonnet 5.5** (monthly fan-out on existing rate limit and cache)
  - data.police.uk, covering England, Wales and NI (Scotland is `OUT_OF_JURISDICTION`):
    - `crimes-street-dates` (24 h TTL) gives the latest month.
    - Then up to 12 monthly `crimes-street/all-crime` calls.
  - Cached per (250 m grid cell, month) for 30 days, with a global token bucket of
    3 requests/s and no burst (documented as 15/s, burst 30, but 429s from about
    5/s in practice; see SOURCES.md).
  - The card shows the 12-month total, counts by category, a month-by-month trend,
    and the share of outcomes that were "no further action".
  - Severity is `INFO` until the LSOA baselines in 4.3 exist. `data_as_of` is the
    latest month.
- [x] **2.6 Report endpoint** — `feat/2.6-report-endpoint`
  - Depends on: 1.5, 2.1, 2.2, 2.3, 2.4, 2.5
  - Model: **Opus 5.5** (integrates every source and the cache)
  - `GET /v1/report?postcode=` wires geocoding into the engine and the registered
    sources.
  - The assembled report is cached for the shortest TTL among the sources used, which
    is 15 minutes while live floods are included.
  - `GET /v1/sources` lists each source's id, name, coverage, TTL, licence,
    attribution and circuit state.
  - OpenAPI documented. An end-to-end handler test with all sources on wiremock.
  - Known gaps from the 1.3 and 1.6 reviews, to fix here:
    - A coalesced cache flight uses its first caller's deadline, so a report with
      more time left can get `TIMEOUT` from a flight started by one with less.
      Give the flight the latest deadline of its waiters, or detach it from caller
      deadlines.
    - Wire `Cache`, the purge job and `UpstreamConfig::from_env` into `serve`.
  - Known gaps from the 2.1–2.4 reviews, to fix here:
    - Map `GeocodeError` onto problem+json as each variant's doc comment says. Add
      the `unsupported-territory` (422) problem type for GY/JE/IM postcodes.
    - Freshness is stamped once per source, from the earliest `retrieved_at` and
      the stalest freshness across all of its `cached_for` reads. As a result:
      - live flood cards (15-minute TTL) show a boundary's retrieval time, which
        can be days old;
      - one stale flood-risk collection marks all three cards stale.
      Let sources stamp freshness per card, or give `Fetcher` a read that does not
      stamp.
    - Decide whether to cache the report from its cards' severities, not from
      whether each source returned `Ok`. Some sources (flood risk) return `Ok` with
      one `UNAVAILABLE` card. Don't cache a report that has an `UNAVAILABLE` card,
      or cap its TTL.
    - `/v1/sources` circuit state: flood risk has one breaker per collection (three
      `UpstreamClient`s), so roll them up per source.
    - Geocode staleness isn't carried into `ReportContext`.
    - `undercroft-upstream` takes the rate-limit token before it waits for a
      concurrency slot, so queued requests fire as a burst when slots free (and
      tokens are spent on requests that then time out waiting). Wait for the slot
      first. This matters most for police (3 req/s, no burst).
    - Crime returns partial months when a cold report runs out of time; months still
      in flight are cancelled with the flight. Detaching flights (above) lets a cold
      cell warm up across reports.
    - `undercroft-upstream`'s `retries_never_run_past_the_deadline` failed once
      locally under full-workspace load (it passed on rerun). Check it for timing
      flakiness.
- [x] **2.7 Contract tests and live smoke** — `test/2.7-contract-suite`
  - Depends on: 2.6
  - Model: **Opus 5.5** (fixture recording design and the contract scenarios)
  - `cargo xtask fixtures record <scenario>` records live responses into
    `fixtures/scenarios/<name>/`.
  - Replay contract tests with insta snapshots:
    1. A constraint-dense English postcode (Bath BA1 and Westminster SW1): WKT →
       GeoJSON, conservation-area containment, listed-building proximity.
    2. Devolved nations (Cardiff CF10, Edinburgh EH1, Belfast BT1): planning.data and
       EA are skipped as `OUT_OF_JURISDICTION` without errors, Scottish crime is
       `OUT_OF_JURISDICTION`, and the banner text is correct.
    3. High flood risk (e.g. Tewkesbury GL20): Flood Zone 2/3 and NaFRA2 classes, and
       the 15-minute TTL on live floods (tested with a mocked clock).
    5. A police 503 and a police timeout: HTTP 200 within the deadline, every other
       card populated, and only Crime `UNAVAILABLE`.
    - Scenario 4 arrives in 3.3.
  - Nightly `live-smoke.yml`:
    - Runs three postcodes against the live APIs, and only checks that the responses
      deserialise.
    - Opens or updates a GitHub issue on failure.

## Phase 3 — Building precision and authenticated sources

> 🔑 Before this phase the maintainer needs:
>
> - an EPC API token (sign in to get-energy-performance-data.communities.gov.uk with
>   GOV.UK One Login)
> - an Ofcom API subscription key (apply on the Ofcom API portal; approval takes time,
>   so apply early)

- [x] **3.1 Ingest framework and UPRN points** ∥ — `feat/3.1-ingest-uprn`
  - Depends on: 0.4, 1.4
  - Model: **Opus 5.5** (41M-row bulk load, atomic swap, spatial indexes)
  - `undercroft-ingest`:
    - Steps: download to `/data/`, verify, then `COPY` into a staging table.
    - The staging table gets its index before an atomic rename swap.
    - A `datasets(name, version, licence, attribution, loaded_at, row_count)` table
      records each load.
  - `undercroft ingest os-open-uprn`: about 41M rows. UPRN → point (BNG, plus a WGS84
    geography column).
  - `undercroft ingest onsud`: UPRN → postcode and LSOA21.
  - Lookups: `uprn_point(uprn)` and `postcode_uprns(postcode)`.
  - Tests run on a 1,000-row sample committed under `fixtures/ingest/`.
  - Disk and RAM needs are documented in the README.
- [x] **3.2 EPC client** ∥ 🔑 — `feat/3.2-epc`
  - Depends on: 2.6
  - Model: **Sonnet 5.5** (a typed client against a documented API)
  - Bearer token from `UNDERCROFT_EPC_TOKEN`; if it is missing the source is
    `NOT_CONFIGURED`.
  - Search: `GET /api/domestic/search?postcode=…` and `?uprn=` (zero-padded to 12
    digits).
  - Certificate: `GET /api/certificate?certificate_number=…`.
  - Picks the latest certificate per UPRN.
  - Limits and caching: rate limit 6,000 requests per 5 minutes; 30-day TTL.
  - Keys on `certificateNumber`; `LMK_KEY` is retired.
  - Records `uprn_source` and treats address-matched UPRNs as lower confidence.
  - Wiremock tests built from documented payloads.
- [x] **3.3 Address picker and UPRN precision** — `feat/3.3-address-resolution`
  - Depends on: 3.1, 3.2
  - Model: **Opus 5.5** (merges sources and handles precision fallback)
  - `GET /v1/postcodes/{pc}/addresses` merges:
    - EPC addresses (UPRN, address lines, band, `uprn_confidence`)
    - ONSUD UPRN points with no address, for "pick your building on the map"
  - Each entry has its coordinates from OS Open UPRN.
  - `GET /v1/report?postcode=&uprn=`:
    - When the UPRN is in OS Open UPRN, coordinates come from there and precision is
      `BUILDING_UPRN`.
    - Otherwise precision falls back to `POSTCODE_CENTROID_ONLY` with a note.
  - Scotland gets `BUILDING_UPRN` like England and Wales (OS Open UPRN and ONSUD cover
    GB); its picker lists ONSUD UPRNs only, and EPC is never called there. NI stays
    postcode-only (`OUTSIDE_GREAT_BRITAIN`).
  - Contract scenario 4 (EPC opt-out or missing UPRN): a clean fallback, with the EPC
    card `UNAVAILABLE` / `NO_PROPERTY_MATCH` and every other worker unaffected.
- [x] **3.4 Energy and fabric catches** ∥ — `feat/3.4-epc-catches`
  - Depends on: 3.3
  - Model: **Sonnet 5.5** (rules on a known model)
  - RUNNING_COSTS cards:
    - Current band vs the private-rented-sector EPC C minimum, which applies to all
      tenancies from 1 Oct 2030. Flag the date as subject to parliamentary approval.
    - Current band vs potential band.
    - Uninsulated solid walls with band E/F/G → RED; band D → AMBER.
    - Roof insulation, glazing, main heating fuel, floor area.
    - Certificate older than 10 years → AMBER ("expired; may not reflect current
      state").
  - Model leaves room for the reformed EPC metrics (cost, fabric, heating, smart
    readiness), expected in the second half of 2027.
- [x] **3.5 Broadband** ∥ 🔑 — `feat/3.5-broadband`
  - Depends on: 3.3
  - Model: **Sonnet 5.5** (a single endpoint plus TTL/terms rules)
  - Ofcom `GET /broadband/coverage/{postcode}` with header `Ocp-Apim-Subscription-Key`
    from `UNDERCROFT_OFCOM_KEY`.
  - Uses the UPRN's row at `BUILDING_UPRN` precision. Otherwise it summarises the
    postcode as best and worst across its UPRNs.
  - Severity: no superfast (≥ 30 Mbit/s) → RED; superfast but no gigabit/ultrafast →
    AMBER.
  - TTL capped at 30 days, as the Ofcom terms require; no dataset building. The
    attribution and disclaimer text Ofcom requires go in `attributions[]`.
  - Rate limit: 100 calls/min (basic tier).
- [x] **3.6 Price paid** ∥ — `feat/3.6-price-paid`
  - Depends on: 3.3
  - Model: **Opus 5.5** (SPARQL and fuzzy PAON/SAON address matching)
  - HM Land Registry SPARQL query by postcode, cached 7 days.
  - Matches the selected property on PAON/SAON against the EPC address when one is
    known; otherwise shows postcode-level sales.
  - Findings:
    - sale history
    - resale within 12 months at more than 20% uplift → AMBER
    - leasehold tenure → AMBER ("check lease length and ground rent; not in open data")
    - new build
    - category B (non-standard) sales
  - Notes the Royal Mail address-data licence.

## Phase 4 — Nearby development and further hazards

- [x] **4.1 Nearby planning applications** ∥ — `feat/4.1-planning-applications`
  - Depends on: 2.7
  - Model: **Sonnet 5.5** (two clients and deduplication)
  - PlanIt `GET /api/applics/json?lat&lng&krad=0.5&recent=…`. Honour 429 and
    `Retry-After`.
  - For London boroughs, also query the London Planning Datahub
    (`/api-guest/applications/_search`) with `geo_distance` on `centroid`.
  - Duplicates are removed by council reference.
  - Severity: a major application approved or pending within 250 m → AMBER.
    Otherwise INFO, listing the nearest 10.
  - Each source has its own enable flag (`UNDERCROFT_ENABLE_PLANIT`,
    `UNDERCROFT_ENABLE_LONDON_DATAHUB`), because neither publishes licence terms (see
    SOURCES.md).
- [x] **4.2 Ground hazards** ∥ — `feat/4.2-ground-hazards`
  - Depends on: 2.7, 3.1
  - Model: **Sonnet 5.5** (an ArcGIS point query plus a small ingest)
  - Coal Authority Development High Risk Area and coal mining reporting area, via an
    ArcGIS REST point query → AMBER/INFO.
  - BGS/UKHSA radon indicative atlas (1 km grid), ingested via 3.1 → AMBER at ≥ 10%
    potential.
  - Confirm each layer's licence in the PR and update SOURCES.md.
- [x] **4.3 Neighbourhood baselines** ∥ — `feat/4.3-baselines`
  - Depends on: 2.7, 3.1
  - Model: **Opus 5.5** (statistical baselines over bulk data; changes crime severity)
  - Ingest English IMD 2025 (the corrected v2 File 7) and WIMD 2025 by LSOA21, for an
    INFO deprivation card. Never compare ranks across nations.
  - Ingest the latest 24 months of data.police.uk bulk archives (12 for the
    baseline, plus the previous 12 for the trend), aggregated to counts per LSOA21,
    then a national percentile per LSOA.
  - Move the crime card's history onto the archives. data.police.uk measured at
    about 3 req/s, so a cold 12-month report used 13 API calls (see SOURCES.md and the
    2.5 review).
    - Keep crime points in PostGIS: location, month, category and outcome.
    - Compute the card's per-month counts for the 250 m cell from those points.
    - Call the API only for months newer than the latest ingested archive month.
      That is usually none, or the newest month only.
    - Keep 2.5's partial-month and `Retry-After` handling for those calls.
    - Read archive months through `Fetcher::record`, with `data_as_of` set to the
      archive month.
    - The archives give the same street-level points as the API, so the counts
      must agree. Add a test that compares one recorded API month with the same
      month from the archive.
  - Crime severity re-tuned: AMBER when the LSOA is in the top decile nationally, or
    its 12-month trend is up more than 25% against the previous 12 months.
- [x] **4.4 EA extras** ∥ — `feat/4.4-ea-extras`
  - Depends on: 2.7
  - Model: **Sonnet 5.5** (repeats the 2.4 pattern)
  - All via EA OGC API Features:
    - Historic landfill sites within 250 m → AMBER
    - Reservoir flood extents → AMBER
    - NCERM coastal erosion zones → RED/AMBER by epoch
- [x] **4.5 Noise** ∥ — `feat/4.5-noise`
  - Depends on: 2.7
  - Model: **Sonnet 5.5** (a WMS point lookup)
  - Defra Round 4 strategic noise mapping (road and rail Lden), read at the point via
    WMS `GetFeatureInfo` or a raster sample.
  - Severity: ≥ 65 dB → AMBER; ≥ 75 dB → RED.
  - England only.
- [x] **4.6 Devolved flood coverage** ∥ — `feat/4.6-devolved-flood`
  - Depends on: 2.7
  - Model: **Sonnet 5.5** (repeats the 2.4 pattern)
  - Wales: Natural Resources Wales Flood Map for Planning / Flood Risk Assessment
    Wales, via DataMapWales WFS.
  - Scotland: SEPA flood maps, via ArcGIS REST.
  - NI stays `OUT_OF_JURISDICTION`, because DfI flood maps are not openly licensed.

## Phase 5 — Production readiness

- [x] **5.1 API keys and client rate limits** — `feat/5.1-api-keys`
  - Depends on: 2.6
  - Model: **Opus 5.5** (security-sensitive authentication)
  - `api_keys` table (argon2 hash, name, quota, created and revoked times).
  - `Authorization: Bearer` middleware, and per-key quotas via `tower_governor`.
  - `undercroft keys create|list|revoke` CLI.
  - Open mode via `UNDERCROFT_REQUIRE_API_KEY=false` for local development.
- [x] **5.2 Observability** ∥ — `feat/5.2-observability`
  - Depends on: 2.6
  - Model: **Sonnet 5.5** (standard OpenTelemetry/Prometheus wiring)
  - OpenTelemetry OTLP traces, with one span per upstream call.
  - Prometheus `/metrics` with, per source: latency histograms, outcome counters,
    cache hit ratio, circuit breaker state, and rate-limiter waits.
- [x] **5.3 Streaming and saved reports** ∥ — `feat/5.3-stream-snapshots`
  - Depends on: 2.6
  - Model: **Opus 5.5** (SSE streaming over the engine, plus retention)
  - `GET /v1/report/stream` sends Server-Sent Events: a `card` event as each source
    finishes, then a `summary` event.
  - Saved reports:
    - `POST /v1/reports` saves a report snapshot.
    - `GET /v1/reports/{id}` returns it, for sharing and export.
    - Snapshots carry an expiry and are purged by a retention job.
- [x] **5.4 Client SDKs** ∥ — `feat/5.4-sdks`
  - Depends on: 2.6
  - Model: **Sonnet 5.5** (code generation and CI wiring)
  - `cargo xtask openapi` writes `openapi.json` to the repo; a CI drift check fails if
    it is out of date.
  - Generated clients:
    - `sdks/typescript` (openapi-typescript and openapi-fetch)
    - `sdks/kotlin` (openapi-generator, Kotlin Multiplatform with Ktor client)
  - Each has a README and a CI build.
- [x] **5.5 Deploy** 🔑 — `ops/5.5-deploy`
  - Depends on: 5.1, 5.2
  - Model: **Opus 5.5** (infrastructure decisions and a runbook)
  - Container image published to GHCR on version tags.
  - Hosting is decided in this PR (default: Fly.io for the API, with managed Postgres
    + PostGIS sized for the UPRN tables).
    - **Decided by the maintainer:** one self-managed VPS running Docker Compose, not
      Fly.io. amd64, 8 GB RAM, 50 GB disk, Debian 13 with Docker Engine and Compose from
      Docker's apt repository, SSH keys only, firewall open on 22, 80 and 443. The domain
      is a setting (`UNDERCROFT_DOMAIN`), not chosen yet. nginx at the edge (TLS from its
      ACME module, `limit_req` per IP). See `docs/RUNBOOK.md`.
  - Secrets management, scheduled ingest refreshes (OS Open UPRN and ONSUD every 6
    weeks, police monthly, IMD yearly), and `docs/RUNBOOK.md`.
  - Per-IP rate limiting at the edge (the host's proxy or load balancer). 5.1
    limits only authenticated keys, so a flood of junk keys can still make
    key checks answer 503 `overloaded` (see ARCHITECTURE.md, API keys).
  - **Must have before launch:** a per-key cap on saved reports (5.3). Each save
    is a row of up to 30 days (`saved_reports.saved_by` records the key), and 60
    saves a minute for 30 days is about 2.6M rows on the same volume as the bulk
    data. Cap the live rows per key (or saves a day), answer 429 past it, and
    document it in API.md.
  - 🔑 The maintainer chooses the host and sets up the account and billing.
- [x] **5.6 Privacy, licences and docs** ∥ — `docs/5.6-compliance`
  - Depends on: 2.6
  - Model: **Sonnet 5.5** (documentation)
  - `docs/DATA-LICENCES.md`: every dataset's licence, attribution text and usage
    restrictions. These include EPC addresses (energy-efficiency purposes only), PPD
    addresses (Royal Mail), and Ofcom terms.
  - Pre-launch licence checks for the owner, found in Phase 3–4 PRs:
    - The owner accepted the risk of using EPC addresses to match price paid sales
      (3.6), even though that is outside the EPC licence's purposes.
    - EA historic landfill is under the EA Conditional Licence, with a one-year
      term that ends it automatically. Confirm or renew it with the EA. Its
      `site_name`/`site_add` can identify a site run by an individual (4.4).
    - Coal Authority Low Risk Area: data.gov.uk lists its licence as
      `notspecified`, while gov.uk says OGL. Confirm with the Authority (4.2).
    - SEPA flood maps: the `Open/Flood_Maps` service says OGL v3.0, but the terms for
      SEPA's flood map viewer limit the maps to personal use, with no commercial use and
      no derived products. Confirm with SEPA that the service's OGL applies to what
      Undercroft serves (4.6).
  - Privacy notes: EPC data is personal data under UK GDPR, cache retention equals
    the TTL, and no query logging of postcodes beyond operational needs.
  - `docs/API.md` quickstart.
- [x] **5.7 Kotlin SDK iOS targets** — `feat/sdk-ios-targets`
  - Depends on: 5.4
  - Model: **Sonnet 5.5** (build wiring and CI)
  - Added after Phase 5 so a Compose Multiplatform mobile app can consume the SDK from
    Android and iOS modules.
  - `sdks/kotlin` gains `iosArm64()` and `iosSimulatorArm64()` with the Ktor Darwin
    engine, and no `iosX64`. The `commonTest` suite runs on the iOS simulator.
  - CI runs `iosSimulatorArm64Test` on the `xcode-27` runner (Xcode 27) in
    `.github/workflows/sdk-kotlin-ios.yml`: on pushes to `main`, nightly and on demand,
    not on pull requests, because GitHub's macOS arm64 runners are capacity-constrained
    (no runner was assigned to `xcode-27` or `macos-26` in five 15-minute attempts).
    A PR that touches `sdks/kotlin` must list a local `./gradlew iosSimulatorArm64Test`
    run in its test plan.
  - An Android library resolves the SDK's `jvm()` variant as a composite build, so no
    Android target is added.

---

Web and mobile clients get their own roadmap once the Phase 2 API contract is stable.
