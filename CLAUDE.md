# CLAUDE.md

Guidance for Claude Code sessions and human contributors working in this repository.
Before writing code, read this file, [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md),
[docs/SOURCES.md](docs/SOURCES.md), and your PR's entry in
[docs/ROADMAP.md](docs/ROADMAP.md).

## Project overview

Undercroft is an open-source, API-first UK property intelligence service. It takes a
postcode, and optionally a UPRN, and returns **Catch Cards**: auditable findings about
planning restrictions, flood risk, crime, energy performance, broadband, price history
and nearby development. Each card carries its severity, how it matched, and its source.

- **API:** Rust, axum and tokio. Contract documented as OpenAPI via `utoipa`.
- **Storage:** Postgres + PostGIS via `sqlx`. It holds the L2 cache and bulk open
  datasets: OS Open UPRN, ONSUD, IMD, police archives.
- **Clients:** web and mobile apps come later and are out of scope for this repo's
  roadmap. They only ever call this API, never upstream government APIs.
- **License:** `MIT OR Apache-2.0`.

The work is split into phases and small PRs, tracked in [docs/ROADMAP.md](docs/ROADMAP.md).

## Crate map

| Path | Crate | Role |
| --- | --- | --- |
| `crates/undercroft-core` | `undercroft-core` | Domain types: `PropertyReport`, `CatchCard`, `Severity`, `Provenance`, `Jurisdiction`, `Postcode`, `Uprn`, errors. No I/O. |
| `crates/undercroft-geo` | `undercroft-geo` | WKT ↔ GeoJSON, simplification, containment, distances, buffers, grid buckets. No I/O. |
| `crates/undercroft-upstream` | `undercroft-upstream` | Shared HTTP client: timeouts, budgeted retries, rate limits, circuit breaker, record/replay fixtures. |
| `crates/undercroft-cache` | `undercroft-cache` | L1 `moka` and L2 Postgres cache, request coalescing, stale-if-error, per-source TTL ceilings. |
| `crates/undercroft-sources` | `undercroft-sources` | One module per source: client or lookup, serde models, `classify()` into Catch Cards. Also `register()` (the source registry) and the postcodes.io `Geocoder`, which runs before the fan-out. Reads bulk datasets through `undercroft-ingest`'s lookups. |
| `crates/undercroft-engine` | `undercroft-engine` | `Source` trait, jurisdiction capability map, parallel fan-out, deadlines, report assembly. |
| `crates/undercroft-ingest` | `undercroft-ingest` | Bulk dataset loaders into PostGIS (staging, then atomic swap), `datasets` table. |
| `crates/undercroft-api` | `undercroft-api` | axum router, handlers, problem+json errors, OpenAPI, middleware. |
| `apps/undercroft` | `undercroft` | The binary: `serve` and `ingest <dataset>` subcommands. |
| `xtask` | `xtask` | Dev tasks: `fixtures record`, `smoke` (nightly live check), `openapi` (writes and checks `openapi.json`). |
| `sdks/typescript`, `sdks/kotlin` | | Client SDKs, generated at build time from the committed `openapi.json`. Not Cargo crates. |
| `deploy` | | Production compose stack, nginx edge, systemd timers and host scripts. See [docs/RUNBOOK.md](docs/RUNBOOK.md). |

Dependency direction: `core` ← `geo`, `upstream`, `cache` ← `engine` ← `sources` ←
`api` ← `apps/undercroft`. The engine defines the `Source` trait and runs whatever
sources it is given; `sources` implements the trait. `ingest` depends on `core`, and
on `upstream` for its downloads. `sources` depends on `ingest` for the lookups that
read the bulk datasets it loaded (radon), through the database pool in
`SourcesConfig::database`. Nothing depends on `api` except the binary. These crates are created empty in PR 0.2 and filled in by
later PRs.

## Hard rules

1. **Clients never call upstream APIs.** Everything goes through this service.
2. **Absence of data is never absence of risk.** An empty upstream result produces a
   `CLEAR` card that always carries the open-data caveat ("none recorded in national
   open data, verify with the local council"). Never return an unconditional green.
3. **Every card states how it matched.** Set `provenance.match_type`, set
   `distance_metres` where relevant, and give the dataset, the retrieval time, and
   whether the result was cached or stale.
4. **Partial failure is normal.** A failing, slow or unconfigured source becomes one
   `UNAVAILABLE` card with an `unavailable_reason`. The report still returns HTTP 200
   inside the overall deadline.
5. **Honour each source's terms.** Use the TTL, rate limit and attribution listed in
   [docs/SOURCES.md](docs/SOURCES.md). Notably:
   - Ofcom data must not be cached longer than 30 days.
   - Scotland's EPC register is never scraped.
   - Attribution strings must end up in the response's `attributions[]`.
6. **Be polite upstream.** Use the shared `undercroft-upstream` client, which applies
   the User-Agent, rate limiting and timeouts. Never build an ad-hoc `reqwest::Client`
   in a source module.
7. **Don't assume, verify.** If a source's real behaviour differs from SOURCES.md,
   fix SOURCES.md in the same PR and say so in the PR body.

## Commands

```bash
docker compose up -d                       # PostGIS (from PR 0.4)
cargo run -p undercroft -- migrate         # apply migrations/ to UNDERCROFT_DATABASE_URL
cargo build --workspace
cargo run -p undercroft -- serve           # API on :8080
cargo run -p undercroft -- ingest <name>   # bulk dataset loaders (from PR 3.1)
cargo run -p undercroft -- keys create --name <name>   # client API key (from PR 5.1)
cargo test --workspace
cargo xtask fixtures record <scenario>     # re-record HTTP fixtures (from PR 2.7)
cargo xtask smoke                          # check live upstream responses still decode (nightly)
cargo xtask openapi                        # rewrite openapi.json; commit it when the API changes (CI checks it)
(cd sdks/typescript && npm ci && npm test) # TypeScript SDK
(cd sdks/kotlin && ./gradlew build)        # Kotlin SDK
```

## Conventions

### Branches

Branches are named `<type>/<pr-id>-<slug>`, for example `feat/2.2-planning-constraints`,
`ci/0.3-ci` or `docs/5.6-compliance`. Each PR gets one branch, cut from an up-to-date
`origin/main` (`git fetch && git switch -c <branch> origin/main`). Each roadmap entry
lists its branch name.

### Commits

- Use [Conventional Commits](https://www.conventionalcommits.org/), e.g.
  `feat(sources): add planning.data client`, `fix(cache): …`, `test(engine): …`,
  `docs: …`, `chore: …`, `ci: …`. The scope is the crate name without the
  `undercroft-` prefix.
- Keep commits small and focused. **Every commit must build and pass
  `cargo test --workspace`.** A PR is typically 3–8 commits.
- Do nothing beyond the roadmap entry. Note follow-ups in the PR body instead.

### Gates (run before every push)

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Shared lints live in the root `Cargo.toml`, and every crate opts in with
`[lints] workspace = true`. `unsafe_code` is forbidden.

### Dependencies

Declare each shared version once in `[workspace.dependencies]` in the root
`Cargo.toml`, and use `foo.workspace = true` in crates. Add a dependency in the PR
that first needs it. Prefer pure-Rust crates (`rustls`, not OpenSSL).
`cargo deny check` must pass.

### Source modules

Each upstream source lives in `crates/undercroft-sources/src/<source>/` and contains:

- `client.rs`: typed requests built on `undercroft-upstream`
- `model.rs`: serde types for the raw upstream payload
- `classify.rs`: pure functions from model to `Vec<CatchCard>`, unit-tested heavily
- `mod.rs`: the `undercroft_engine::Source` implementation (id, jurisdictions,
  requirements, TTL, timeout, stand-in card, attributions, `fetch`, `classify`).
  `fetch` reads through the `Fetcher` it is given (`cached`, or `record` for data
  read from PostGIS) and returns a `SourceError` on failure; the engine, not the
  source, builds `UNAVAILABLE` cards and stamps freshness from what was recorded.

Register the source in the source registry. Parallel PRs will each add a line there,
so expect trivial rebase conflicts and resolve them by keeping both lines.

### Tests

- **Never call live upstream APIs in tests.** Use `wiremock`, or recorded fixtures
  replayed through `undercroft-upstream` (`UNDERCROFT_FIXTURES=replay`), stored under
  `fixtures/<source>/`.
- Record fixtures with `cargo xtask fixtures record`. Recording happens by hand, never
  in CI. Trim fixtures to what the test needs.
- Use `insta` snapshots for full `PropertyReport` JSON and for OpenAPI output.
- Database tests use `#[sqlx::test]` against PostGIS: docker compose locally, a
  service container in CI.
- Live checks against real APIs only run in the nightly `live-smoke` workflow (from
  PR 2.7).

### Secrets

- Never commit API keys or tokens. Configuration comes from environment variables
  prefixed `UNDERCROFT_`, e.g. `UNDERCROFT_DATABASE_URL`, `UNDERCROFT_EPC_TOKEN`,
  `UNDERCROFT_OFCOM_KEY`. `.env.example` documents them, with no values.
- A source whose key is missing reports `UNAVAILABLE` / `NOT_CONFIGURED`. It must not
  fail startup.
- Never commit bulk datasets. `undercroft ingest` downloads them into `/data/`, which
  is gitignored.

### Pull requests

1. Tick your PR's checkbox in `docs/ROADMAP.md`, as its own commit
   (`docs(roadmap): tick <ID>`).
2. Push and open the PR with `gh pr create`. The title is the Conventional Commit form
   of the roadmap title, e.g. `feat(sources): planning constraints (2.2)`.
3. Use this PR body format:

   ```markdown
   Roadmap: <ID> <title>

   ## Summary
   <what changed and why, 2–5 bullets>

   ## Commits
   - <type(scope): subject>
   - …

   ## Test plan
   - [x] cargo fmt --check
   - [x] cargo clippy --workspace --all-targets -- -D warnings
   - [x] cargo test --workspace
   - [ ] <manual checks, if any>

   ## Upstream notes
   <anything learned about a source that differs from docs/SOURCES.md, or "None">

   ## Follow-ups
   <anything deliberately left out, or "None">
   ```

4. Get CI green, then stop. Do not start the next PR.

## Per-PR session prompt

Every PR runs in its own Claude Code session, in its own worktree of the repo, with
this prompt (only the ID and title change):

```
Implement PR <ID> "<title>" for Undercroft (github.com/charles-niekirk/undercroft).

1. Read CLAUDE.md, docs/ARCHITECTURE.md, docs/SOURCES.md and the "<ID>" entry in
   docs/ROADMAP.md (plus the merged PRs it depends on) before writing code.
2. git fetch && branch from origin/main as <type>/<ID>-<slug>.
3. Build it in small, concise Conventional Commits; every commit must build and
   pass tests. No scope creep beyond the roadmap entry. Note follow-ups in the PR.
4. Never call live upstream APIs in tests; use wiremock or recorded fixtures.
5. Before pushing: cargo fmt --check, cargo clippy --workspace --all-targets
   -- -D warnings, cargo test --workspace.
6. Tick the PR's checkbox in docs/ROADMAP.md (as its own commit).
7. Push and open the PR with `gh pr create` (summary, commits, test plan,
   upstream notes). Get CI green, then stop. Do not start the next PR.
```

Example: `Implement PR 2.2 "Planning constraints" for Undercroft …`.

PRs marked **∥** in the roadmap can run in parallel with their siblings once their
shared dependency has merged. Merge a PR before starting any session that depends on it.
