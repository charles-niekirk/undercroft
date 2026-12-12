# Undercroft

**The catches that property listings leave out.**

Undercroft is an open-source API that takes a UK postcode, and optionally a specific
building (UPRN), and returns the legal, environmental, structural and connectivity
risks that mainstream property portals omit or bury. Examples are conservation areas,
Article 4 directions, nearby listed buildings, flood zones, surface water risk, crime
trends, energy performance, broadband and price history.

It is API-first. A web app and a mobile app will use it later.

> **Status:** early development. The server only answers `/healthz` so far. See
> [docs/ROADMAP.md](docs/ROADMAP.md).

## Principles

- **Catch Cards, not opaque scores.** Each finding is a `RED`, `AMBER`, `INFO`,
  `CLEAR` or `UNAVAILABLE` card. It has a plain-English explanation and a link to its
  source.
- **Every card says how it matched.** For example, "inside the conservation area
  polygon" versus "a Grade II listed building 18 m away".
- **No data is not the same as no risk.** An empty upstream result is shown as "none
  recorded in national open data". It is never shown as an unconditional all-clear.
- **Partial failures are survivable.** If one government API times out, the report
  still returns every healthy source. Only the failed one is marked `UNAVAILABLE`.

## Example request (planned)

```bash
curl 'http://localhost:8080/v1/report?postcode=BA1%201LN'
```

## Run locally

You need Rust (stable) and Docker with Compose.

1. Start PostGIS and wait for it to report healthy:

   ```bash
   docker compose up -d --wait
   ```

2. Point Undercroft at it. Configuration comes from `UNDERCROFT_*` environment
   variables, all listed in `.env.example`; so far only the database URL is read.
   `DATABASE_URL` is for database tests (`#[sqlx::test]`). The values match the
   compose stack and CI.

   ```bash
   export UNDERCROFT_DATABASE_URL=postgres://undercroft:undercroft@localhost:5432/undercroft
   export DATABASE_URL=$UNDERCROFT_DATABASE_URL
   ```

3. Apply the migrations in `migrations/`, then start the API on port 8080:

   ```bash
   cargo run -p undercroft -- migrate
   cargo run -p undercroft -- serve
   curl http://localhost:8080/healthz   # from another terminal: ok
   ```

   `/v1` needs an API key unless `UNDERCROFT_REQUIRE_API_KEY=false`, which
   `.env.example` sets for local development. To try it with keys, create one
   (it is printed once) and send it as a bearer token:

   ```bash
   cargo run -p undercroft -- keys create --name local
   curl -H "Authorization: Bearer <key>" 'http://localhost:8080/v1/sources'
   ```

### Bulk datasets

`undercroft ingest <dataset>` downloads a dataset's current release, verifies it
and loads it into PostGIS. Run `migrate` first: `ingest` and `keys` check the
database has every migration they need, but never apply one. Building-level
lookups (from PR 3.3) need both of these:

```bash
cargo run --release -p undercroft -- ingest os-open-uprn   # UPRN → point
cargo run --release -p undercroft -- ingest onsud          # UPRN → postcode, LSOA21
```

Downloads go into `data/<dataset>/` (or `UNDERCROFT_DATA_DIR`), which is gitignored.
The latest one is kept, so a rerun reuses it and skips a release that is already
loaded; older ones are deleted after a successful load. Delete the latest too once
it is loaded if you need the space.

`--force` loads a release even if it is already loaded, older than the live one,
or has under 90% of the live row count. Without it, those are refused and the live
table is left alone.

Measured on an Apple Silicon Mac, with PostGIS under amd64 emulation, on 2026-12-08:

| Dataset | Download | Rows | Load time | Table + indexes |
| --- | --- | --- | --- | --- |
| `os-open-uprn` (2026-10) | 620 MB | 41.7M | 2 min 10 s (42 s download, 79 s copy, 7 s index) | 4.0 GB + 0.9 GB |
| `onsud` (Sep 2026) | 1.2 GB | 41.6M | 2 min 5 s (69 s download, 18 s copy, 36 s index) | 2.4 GB + 1.2 GB |

- **Disk:** about 10.5 GB for both: 1.8 GB of downloads and 8.5 GB in Postgres. A
  reload builds the new table next to the old one, so allow another 5 GB of headroom
  in Postgres.
- **RAM:** `undercroft ingest` streams the files and stayed under 60 MB. On top of
  its usual buffers, Postgres uses up to 256 MB (`maintenance_work_mem`) to build
  the indexes.
- The times are for a release build (`--release`).

To geocode against a self-hosted [postcodes.io](https://postcodes.io/docs/self-host)
instead of the public one, start the optional `postcodes` profile, then set
`UNDERCROFT_POSTCODES_URL=http://localhost:8000`. Its database image is a download of
about 400 MB and restores a dump on first start, which takes a minute or more.

```bash
docker compose --profile postcodes up -d --wait
```

To run the container image instead of `cargo run`:

```bash
docker build -t undercroft .
docker run --rm -p 8080:8080 undercroft
```

The image is distroless and runs as a non-root user. It can also apply the migrations
to the compose database:

```bash
docker run --rm --network undercroft_default \
  -e UNDERCROFT_DATABASE_URL=postgres://undercroft:undercroft@postgis:5432/undercroft \
  undercroft migrate
```

Stop everything with `docker compose --profile postcodes down`. Add `-v` to delete
the database volumes as well.

## Stack

- Rust, [axum](https://github.com/tokio-rs/axum) and tokio
- Postgres with PostGIS, for the cache and bulk open datasets
- OpenAPI via `utoipa` (committed as [`openapi.json`](openapi.json)), with generated
  [TypeScript](sdks/typescript/README.md) and [Kotlin Multiplatform](sdks/kotlin/README.md) clients

## Documentation

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): design, crates, request pipeline, domain model
- [docs/SOURCES.md](docs/SOURCES.md): every upstream data source, with its endpoint, auth, limits, licence and caveats
- [docs/ROADMAP.md](docs/ROADMAP.md): phased PR plan
- [docs/RUNBOOK.md](docs/RUNBOOK.md): running it in production: provisioning, deploys, datasets, disk, backups
- [CLAUDE.md](CLAUDE.md): contributor and agent conventions

## Data licensing

Most data comes from UK public bodies under the
[Open Government Licence v3.0](https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/).
Some sources carry extra terms:

- Address fields in EPC and Price Paid data are Royal Mail and Ordnance Survey data.
- Ofcom requires its own attribution and caps caching at one month.
- PlanIt and the London Datahub publish no licence terms.

See [docs/SOURCES.md](docs/SOURCES.md) for the details. Every API response carries the
attributions it needs.

Undercroft gives information, not advice. Its output is no substitute for a survey,
local searches or a conveyancer.

## License

The code is licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
