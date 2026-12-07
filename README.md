# Undercroft

**The catches that property listings leave out.**

Undercroft is an open-source API that takes a UK postcode, and optionally a specific
building (UPRN), and returns the legal, environmental, structural and connectivity
risks that mainstream property portals omit or bury. Examples are conservation areas,
Article 4 directions, nearby listed buildings, flood zones, surface water risk, crime
trends, energy performance, broadband and price history.

It is API-first. A web app and a mobile app will use it later.

> **Status:** planning. Nothing runs yet. See [docs/ROADMAP.md](docs/ROADMAP.md).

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

## Stack

- Rust, [axum](https://github.com/tokio-rs/axum) and tokio
- Postgres with PostGIS, for the cache and bulk open datasets
- OpenAPI via `utoipa`, so web and mobile clients can be generated

## Documentation

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): design, crates, request pipeline, domain model
- [docs/SOURCES.md](docs/SOURCES.md): every upstream data source, with its endpoint, auth, limits, licence and caveats
- [docs/ROADMAP.md](docs/ROADMAP.md): phased PR plan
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
