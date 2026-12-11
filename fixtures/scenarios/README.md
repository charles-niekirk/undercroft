# Contract scenarios

Recorded upstream responses for the contract tests in
`crates/undercroft-api/tests/scenarios.rs` (roadmap 2.7). Each directory is one
scenario, with a directory per source inside it, in the format of
[`../README.md`](../README.md). The tests replay them with
`UNDERCROFT_FIXTURES=replay` semantics and never touch the network.

| Scenario | Postcodes | What it pins down |
| --- | --- | --- |
| `constraint-dense` | BA1 1LN, SW1P 3PA | Conservation areas, listed buildings, World Heritage Sites; WKT to GeoJSON |
| `devolved` | CF10 3RB, EH1 1RE, BT1 5GS | England-only sources out of jurisdiction; no crime in Scotland; the banner |
| `high-flood-risk` | GL20 5SL | Flood Zone 3, NaFRA2 risk bands, live warning areas, the 15-minute TTL |
| `epc-fallback` | DE22 1HN, and UPRN 999000000001 in it | EPC `NO_PROPERTY_MATCH` without a UPRN and for a UPRN with no certificate, every other card unchanged; building-precision wording |

The police-failure scenario replays `constraint-dense` with data.police.uk on a
mock server, so it has no directory of its own.

No scenario records Ofcom broadband: its rows are per-UPRN data (each with an address), and its terms do not let us keep a dataset of them. So scenarios run it without a key, and its card is `UNAVAILABLE` / `NOT_CONFIGURED`, which the suite and the recorder expect. Its replayed fixtures are in `fixtures/ofcom_broadband/`.

Nor does any scenario have a database, so radon (which reads the ingested BGS atlas from PostGIS) is `UNAVAILABLE` / `NOT_CONFIGURED` in every scenario, and out of jurisdiction in Belfast; it is tested against loaded sample squares in `crates/undercroft-sources/tests/radon.rs` and the API's `report.rs`. Defra's noise maps (4.5) are recorded for every English postcode: one WCS window per mode at postcode precision, and at building precision for `epc-fallback`'s UPRN. The service answers 429 above about three requests a second, which a postcode's two requests and the recorder's pauses stay well under. The Coal Authority is recorded in every scenario (each postcode is outside the reporting area, so `CLEAR`); its Wigan and Wakefield fixtures in `fixtures/coal_authority/` cover the AMBER and INFO cases.

`epc-fallback` also records a report for a made-up UPRN. The recorder has no
database, so it reports the UPRN at building precision pinned at the
postcode's centre: the point-based sources make the postcode's own requests,
and only the EPC register is asked about the UPRN (it answers 404, no
certificates). The test loads the same UPRN at that point into OS Open UPRN
and ONSUD. Recording it needs `UNDERCROFT_EPC_TOKEN`; the token is never
written (the header is `REDACTED`). Its EPC fixtures must pass the allow-list
in `crates/undercroft-sources/tests/epc.rs`, like `fixtures/epc/`.

## Recording

```bash
cargo xtask fixtures list
cargo xtask fixtures record <scenario>   # or --all
```

This calls the live APIs, so run it by hand, never in CI. It runs each
postcode's report through the real pipeline with the transport in `record`
mode, into `<scenario>.recording/`, pausing 20 s between postcodes for the
police's rate limit. It refuses the recording, leaving the scenario as it
was, if any upstream answered 429 or 5xx, or any card is `UNAVAILABLE` (other
than out of jurisdiction) or the report partial. Otherwise it trims what was
recorded, replays it, fails if the replayed cards differ from the recorded
ones (apart from fetch times and what trimming cuts), and only then replaces
the scenario's directory. Then update the snapshots and review the diff:

```bash
INSTA_UPDATE=always cargo test -p undercroft-api --test scenarios
git diff crates/undercroft-api/tests/snapshots
```

Upstreams are slow at times (an EA warnings list has taken 27 s on a cold
cache, past its 3 s timeout). Each postcode is asked twice, which catches
some of these misses; if a recording is refused, record again a minute later.

## Trimming

Trimming keeps the fixtures to about a megabyte in all:

- **Areas are clipped** to a box around the scenario's postcodes: 25 m for the
  EA flood maps, which are only tested for containing the point, and 2 km for
  everything else (flood warning areas). An area with nothing in the box
  shrinks to a speck at its first vertex, outside every box. So the cards'
  geometries are clipped too.
- **data.police.uk months** keep 25 crimes each, picked evenly through the
  month, with only the fields that are counted, so the crime card's totals
  are not the real ones. The month list
  keeps only the months.
- Coordinate pairs and other number arrays are written on one line.
- **HM Land Registry Price Paid** answers keep every row, but with made-up
  streets, house and flat numbers, building names, prices (each ending in
  123) and transaction ids, and a locality only where it is the town: a real
  address and price would name a real sale and its buyer's home. Postcodes,
  dates, towns and the kinds of sale are kept. A test in
  `crates/undercroft-sources/tests/price_paid.rs` checks this.
