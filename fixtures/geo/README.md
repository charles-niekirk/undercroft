# Geo fixtures

Small hand-typed WGS84 geometries used by `undercroft-geo` tests. They are
approximations placed around central Bath, **not** real planning.data or
Environment Agency records, and they are not for any use beyond testing.

| File | Shape | Stands in for |
| --- | --- | --- |
| `bath-conservation-area.wkt` | `POLYGON`, 11 vertices | a planning.data `conservation-area` boundary |
| `bath-abbey-listed-building.wkt` | `POINT` | a planning.data `listed-building` point |
| `multipolygon-with-hole.wkt` | `MULTIPOLYGON` with a hole | a green-belt style boundary |
| `flood-area.geojson` | GeoJSON `Polygon` | an EA flood-area polygon |
