# EA flood-monitoring fixtures

Real responses from the Environment Agency's real-time flood-monitoring API
(`https://environment.data.gov.uk/flood-monitoring`), recorded by hand on
2026-12-07 for `crates/undercroft-sources/tests/flood_live.rs`. Contains
Environment Agency information, under the
[Open Government Licence v3.0](https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/).

| Scenario | Point | What the EA said that day |
| --- | --- | --- |
| Clanfield, Oxfordshire (`OX18 2HG`) | 51.724292, -1.550952 | One Flood Alert (level 3) in force for `061WAF23ThmsTrbs`, whose area contains the point |
| Bath city centre (`BA1 1LN`) | 51.38115, -2.357863 | Nothing in force within 5 km; five warning areas within 2 km, none containing the point |

The files are keyed by request, so each scenario's lists are named by the
centre of the point's 250 m grid cell (the source queries there, not at the
exact point).

## Trimmed

Boundary (`.../polygon`) responses were trimmed to keep the repository small:
each `MultiPolygon` keeps only the member polygon that contains a scenario's
point or, where none does, the one nearest to it. The rest of each file is as
recorded. The three lists (`floods`, `floodAreas`) are untouched.

## Re-recording

By hand, never in CI:

```
UNDERCROFT_FIXTURES=record cargo test -p undercroft-sources --test flood_live recorded -- --test-threads=1
```

Then trim the boundaries again. The Clanfield test needs a Flood Alert or
Warning in force at that location, which a re-recording only has if the EA
has one that day: pick another point inside a warned area, or restore the
alert by hand, and update the table above. Warnings are short-lived, which is
why they are recorded here rather than read live.
