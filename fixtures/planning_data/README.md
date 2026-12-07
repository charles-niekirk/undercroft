# planning.data.gov.uk fixtures

Recorded by hand on 2026-12-07 from `https://www.planning.data.gov.uk/entity.json`
by running `crates/undercroft-sources/tests/planning.rs` with `FixtureMode::Record`.
Each scenario makes three requests: the point query over the area datasets, the
~30 m buffer over listed buildings, outlines and Heritage at Risk, and the 250 m
buffer over brownfield land.

| Scenario | Point | Finds |
| --- | --- | --- |
| Bath (BA1 1LN) | 51.38115, -2.357863 | World Heritage Site, conservation area, 9 listed buildings within 30 m |
| Central Oxford | 51.752, -1.2577 | Article 4 (HMO) direction, conservation area, listed buildings and outlines, 2 brownfield sites (one ended in 2021) |
| The Fens | 52.85, -0.05 | nothing |

**Trimmed:** boundaries over 8 KB of WKT (Bath's World Heritage Site and
conservation area, Oxford's conservation area and Article 4 area) were thinned
to every sixth vertex of each ring, so the files stay small. Points and the
remaining fields are as recorded.

Contains public sector information licensed under the
[Open Government Licence v3.0](https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/);
© Historic England 2026; contains Ordnance Survey data © Crown copyright and
database right 2026.
