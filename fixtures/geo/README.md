# Geo fixtures

WGS84 geometries used by `undercroft-geo` tests. One is a real planning.data
boundary; the rest are small hand-typed approximations around central Bath that
are **not** real records. None is for any use beyond testing.

| File | Shape | Stands in for |
| --- | --- | --- |
| `planning-data-bath-conservation-area.wkt` | **real** `MULTIPOLYGON`, ~3,500 vertices, 72 KB | planning.data `conservation-area` entity 44006636 ("Bath") |
| `bath-conservation-area.wkt` | `POLYGON`, 11 vertices (hand-typed) | a small conservation-area boundary |
| `bath-abbey-listed-building.wkt` | `POINT` (hand-typed) | a planning.data `listed-building` point |
| `multipolygon-with-hole.wkt` | `MULTIPOLYGON` with a hole (hand-typed) | a green-belt style boundary |
| `flood-area.geojson` | GeoJSON `Polygon` (hand-typed) | an EA flood-area polygon |

## Provenance of the real fixture

`planning-data-bath-conservation-area.wkt` is the `geometry` field of one entity,
recorded by hand once on 2026-12-07 with:

```
GET https://www.planning.data.gov.uk/entity.json?latitude=51.3811&longitude=-2.3590&dataset=conservation-area&limit=1
```

The entity is dataset `conservation-area`, reference `5113`, name "Bath",
organisation-entity 38, entry-date 2026-10-10. Only the WKT string was kept; the
rest of the response was discarded. Contains public sector information licensed
under the [Open Government Licence v3.0](https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/).
Tests never fetch it live. To re-record, run the request above by hand and
replace the file with the entity's `geometry` string.
