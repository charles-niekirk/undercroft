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

The police-failure scenario replays `constraint-dense` with data.police.uk on a
mock server, so it has no directory of its own.

## Recording

```bash
cargo xtask fixtures list
cargo xtask fixtures record <scenario>   # or --all
```

This calls the live APIs, so run it by hand, never in CI. It deletes the
scenario's directory, runs each postcode's report through the real pipeline
with the transport in `record` mode, trims what was recorded, then replays it
and fails if the replayed cards differ from the recorded ones (apart from
fetch times and what trimming cuts). Then update the snapshots and review
the diff:

```bash
INSTA_UPDATE=always cargo test -p undercroft-api --test scenarios
git diff crates/undercroft-api/tests/snapshots
```

Upstreams are slow at times (an EA warnings list has taken 27 s on a cold
cache, past its 3 s timeout). If a card comes out `TIMEOUT`, record again.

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
