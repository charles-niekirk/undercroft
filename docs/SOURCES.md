# Data sources

Every upstream source Undercroft uses or plans to use. Each entry covers the endpoint,
auth, rate limits, cache TTL, licence and known caveats.

**Verified 2026-12-07** against official docs and live calls. If you find the live
behaviour differs from what's written here, fix this file in your PR and mention it
under "Upstream notes" in the PR body.

The licence, attribution text, retention and open licence questions for each source are
collected in [DATA-LICENCES.md](DATA-LICENCES.md). The request-level guide is
[API.md](API.md).

---

## Summary

| Source | Used for | Auth | Coverage | Limit | TTL | Roadmap |
| --- | --- | --- | --- | --- | --- | --- |
| postcodes.io | Geocode, country, LSOA21 | None | UK | None published (self-hostable) | 30 d | 2.1 |
| planning.data.gov.uk | Planning constraints | None | England | "Polite" | 7 d | 2.2 |
| EA flood-monitoring | Live warnings and alerts | None | England | None published | 15 min (floods), 7 d (areas) | 2.3 |
| EA Flood Map for Planning (OGC API) | Flood Zones 2/3 | None | England | None published | 30 d | 2.4 |
| EA NaFRA2 RoFRS / RoFSW (OGC API) | Long-term flood risk | None | England | None published | 30 d | 2.4 |
| data.police.uk API | Street-level crime | None | E, W, NI (not Scotland) | Documented 15 req/s, burst 30; **in practice about 5 req/s** | 24 h (month list), 30 d (per cell and month) | 2.5 |
| OS Open UPRN (bulk) | UPRN → coordinates | None | GB | n/a | Every 6 weeks | 3.1 |
| ONSUD (bulk) | UPRN → postcode, LSOA | None | GB | n/a | Every 6 weeks | 3.1 |
| EPC API | Address list, energy and fabric | Bearer token (GOV.UK One Login) | E & W | 6,000 / 5 min | 30 d | 3.2 |
| Ofcom broadband | Coverage per UPRN | Subscription key (approval) | UK | 100/min, 50k per 28 d (basic) | 7 d (terms: ≤ 1 month) | 3.5 |
| HMLR Price Paid (SPARQL) | Sales history, tenure | None | E & W | "Polite" | 7 d | 3.6 |
| PlanIt | Nearby planning applications | None (opt-in flag) | UK councils | **About 1 req/min is what its FAQ asks for**, 300/day cap, 429 + Retry-After | 24 h | 4.1 |
| London Planning Datahub | Nearby applications (London) | None (opt-in flag) | London | None published (we use 2 req/s, burst 4) | 24 h | 4.1 |
| Coal Authority (ArcGIS Online) | Coal mining reporting area | None | GB coalfields | None published (we use 5 req/s per layer, 10 req/s in all) | 30 d | 4.2 |
| BGS/UKHSA radon atlas (bulk) | Radon potential (1 km) | None | GB | n/a | Yearly | 4.2 |
| IMD 2025 / WIMD 2025 (bulk) | Deprivation | None | E / W | n/a | Yearly | 4.3 |
| data.police.uk archives (bulk) | LSOA crime baselines | None | E, W, NI | n/a | Monthly | 4.3 |
| EA historic landfill (OGC API), reservoir flood extents (WFS), NCERM (OGC API) | Environmental extras | None | England | None published | 30 d | 4.4 |
| Defra strategic noise maps, round 4 (WCS) | Road and rail noise (Lden) | None | England | **429 at about 3 requests a second**; we use at most 2 a second (1 a second per mode) | 90 d | 4.5 |
| NRW Flood Risk Assessment Wales (WFS) | Flood risk, Wales | None | Wales | None published | 30 d | 4.6 |
| SEPA flood maps (ArcGIS REST) | Flood likelihood, Scotland | None | Scotland | None published | 30 d | 4.6 |

The default licence is the
[Open Government Licence v3.0](https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/)
(OGL). Exceptions and extra terms are listed under each source.

---

## postcodes.io

- **Endpoint:** `GET https://api.postcodes.io/postcodes/{postcode}`.
  `GET /terminated_postcodes/{postcode}` tells a terminated postcode apart from one
  that never existed.
- **Fields used:**
  - `latitude`, `longitude`, `eastings`, `northings`
  - `country`, `admin_district`
  - `lsoa21` and `codes.lsoa21` (GSS code, e.g. `E01014371`)
  - `msoa21`, `oa21`
- **⚠ Do not use `index_of_multiple_deprivation`.** For England it is the **IMD 2019**
  rank, even though the dataset itself is current. For Wales, Scotland and NI the same
  field holds each nation's own index, and those can't be compared across nations.
  Use IMD 2025 (see below).
- **Verified 2026-12-07 (live calls):**
  - **Northern Ireland:** `eastings` and `northings` for BT postcodes are **Irish
    Grid** (EPSG:29902), not British National Grid: BT1 5GS (Belfast city centre) gives
    333832, 374014. Undercroft leaves `Coordinates.bng` empty for Northern Ireland and
    uses only `latitude` and `longitude` there.
  - **Channel Islands and Isle of Man:** JE, GY and IM postcodes are found, with
    `country` of `Channel Islands` or `Isle of Man` and `null` latitude, longitude,
    eastings and northings. They are not in `Country`, so Undercroft answers them with
    a 422 "not supported" without calling postcodes.io.
  - **Terminated postcodes:** a 404 from `/postcodes/{pc}` for a terminated postcode
    already carries a `terminated` object (`year_terminated`, `month_terminated`).
    `/terminated_postcodes/{pc}` is asked only when the 404 lacks it (older
    self-hosted versions). Both 404 with a JSON body and `"status": 404`; any other 404
    (e.g. a proxy's HTML page) is treated as an upstream failure, not a missing postcode.
    An unknown postcode is also a 404, as is one that postcodes.io thinks malformed.
  - **LSOA:** top-level `lsoa21` is the LSOA's *name*; `codes.lsoa21` is the GSS code.
    For Scotland `codes.lsoa21` is a data zone (`S01…`) and for Northern Ireland a small
    area (`N21…`); only `E01…` and `W01…` codes are kept as `lsoa21`.
  - Postcodes are matched ignoring case and spaces.
- **Attribution** (in the report's `attributions[]`): "Contains OS data © Crown
  copyright and database right YYYY. Contains Royal Mail data © Royal Mail copyright and
  database right YYYY. Source: Office for National Statistics licensed under the Open
  Government Licence v3.0." (YYYY is the year of the lookup.)
- **Self-hosting:** Docker images `idealpostcodes/postcodes.io` and
  `idealpostcodes/postcodes.io.db` (see https://api.postcodes.io/docs/self-host).
  Supported via `UNDERCROFT_POSTCODES_URL` and the `postcodes` compose profile.
- **Licence:** OGL; contains OS and Royal Mail data (the ONS Postcode Directory).

## planning.data.gov.uk

- **Endpoint:** `GET https://www.planning.data.gov.uk/entity.json`. There is also
  `entity.geojson`, which returns a FeatureCollection.
- **Filters:**
  - `latitude` + `longitude` → entities whose geometry contains the point
  - `geometry=<WKT>` with `geometry_relation=intersects|within|…` → used for buffer
    and proximity queries
  - repeated `dataset=` values, and `limit`
  - `field=` to trim the response
- **Gotchas:**
  - `point=` is **not** a filter. It is only a response field; passing it returns
    unfiltered results.
  - `offset` is not allowed together with location filters, and results are capped
    at 10,000.
  - `listed-building`, `brownfield-land` (and probably `tree`) entities are
    **points**, so a point query never matches them. Use a buffer polygon instead.
- **Response fields:** `entity`, `name`, `dataset`, `reference`,
  `organisation-entity`, `geometry` (WKT), `point` (WKT), `entry-date`, `start-date`,
  `end-date`, `documentation-url`, `quality`.
- **Datasets and entity counts:**

  | Dataset | Count | Note |
  | --- | --- | --- |
  | conservation-area | 10,710 | |
  | listed-building | 382,395 | points |
  | listed-building-outline | 135,179 | alpha |
  | green-belt | 181 | |
  | article-4-direction-area | 7,639 | 121 providers |
  | tree-preservation-zone | 105,219 | |
  | tree | 275,332 | |
  | brownfield-land | 40,269 | |
  | scheduled-monument | 20,163 | |
  | world-heritage-site | 40 | |
  | park-and-garden | 1,723 | |
  | area-of-outstanding-natural-beauty | 34 | |
  | site-of-special-scientific-interest | 4,128 | |
  | ancient-woodland | 44,375 | |
  | heritage-at-risk | 5,490 | |

  Also worth noting: `title-boundary` (HMLR INSPIRE polygons),
  `agricultural-land-classification` and `infrastructure-project`.
- **Don't use:**
  - `flood-risk-zone`: entries are dated 2023-08, before the NaFRA2 rebuild. Use the
    EA endpoint below.
  - `planning-application`: still 0 entities and alpha. Use PlanIt or the London
    Datahub instead.
- **Coverage caveat:** England only. Datasets supplied by local planning authorities
  (conservation areas, Article 4, TPOs) are incomplete and depend on the council. An
  empty result must say "none recorded in national open data; verify with <LPA>".
- **Verified 2026-12-07 (live calls, PR 2.2):**
  - `listed-building` **and `brownfield-land`** entities have an empty `geometry`
    (`""`); their location is only in `point`. Every empty field is `""`, not
    `null`.
  - `world-heritage-site-buffer-zone` exists (9 entities), alongside
    `world-heritage-site`.
  - `limit` is at most **500**; `limit=1000` is a 422. `count` is the total number
    of matches whatever the `limit`.
  - An unknown dataset or an unparseable `geometry` is a **422** with a pydantic
    `detail` body, never an empty result.
  - Without `dataset=`, a point query returns unrelated datasets too (`border`,
    `local-resilience-forum-boundary`, `agricultural-land-classification`, …).
  - `field=` works for dataset-specific fields too (`listed-building-grade`,
    `site-address`), and trims the response to just those.
  - **⚠ Date fields must be asked for with underscores.** `field=end-date`,
    `field=start-date` and `field=entry-date` answer `""` for every entity, while
    `field=end_date` (and so on) gives the date, still under the hyphenated key.
    Other fields accept either spelling.
  - Ended designations are returned: 186 of the first 500 `brownfield-land`
    entities have an `end-date`, and one of the two brownfield sites near
    Carfax, Oxford ended on 2021-02-26.
  - An unfiltered query reports `"count": 10000, "count_is_capped": true`.
    Undercroft treats a capped count, a count above what was returned, a dataset
    it did not ask for, or an entity more than 50 m beyond the query's reach as a
    failed request, never as "nothing here".
  - The same designation can appear once per publisher: at one New Forest point
    the same Article 4 directions come from both the district and the national
    park authority, with different entity numbers.
  - Responses can be large. One New Forest point returns 1.5 MB (four Article 4
    boundaries of 370 KB of WKT each); a point in Epping Forest's green belt
    returns 317 KB. Undercroft measures distances on the full geometry, then keeps
    only an 8 KB simplified outline per entity in the cache.
  - Entities carry `end-date`; Undercroft ignores those whose end date has passed.
    Each card's `data_as_of` is the newest `entry-date` among its entities.
  - Each dataset's required attribution is in `/dataset.json` (`attribution-text`):
    Historic England (conservation areas, listed buildings, scheduled monuments,
    World Heritage Sites, parks and gardens, Heritage at Risk), Natural England
    (AONB, SSSI, ancient woodland), OS OpenData (green belt) and Crown copyright
    (Article 4, TPO zones, brownfield land, listed building outlines). Historic
    England's asks for the date the data was obtained; each card's `retrieved_at`
    gives it.
  - Listed building points sit on the building, so a postcode centroid can land a
    few metres from one: BA1 1LN's centre is 3 m from the grade II 4 and 5, Terrace
    Walk, Bath.
- **Rate limit:** none published; the docs ask for polite use. Undercroft keeps to
  10 requests a second (burst 30); a report makes three.
- **Licence:** OGL. Some datasets contain OS data, so attribute OS.

## Environment Agency — real-time flood monitoring (live warnings)

- **Endpoints:**
  - `GET https://environment.data.gov.uk/flood-monitoring/id/floods?lat=&long=&dist=`
    returns active warnings and alerts.
  - `GET …/id/floodAreas?lat=&long=&dist=` returns the warning and alert areas
    nearby. `dist` is in km. Each area links a `polygon` (GeoJSON) for the
    containment check.
- **Severity levels:**

  | Level | Meaning |
  | --- | --- |
  | 1 | Severe Flood Warning (danger to life) |
  | 2 | Flood Warning |
  | 3 | Flood Alert |
  | 4 | Warning no longer in force |

- **Update cadence:** about every 15 minutes; the service itself caches for 300 s
  (`cache-control: max-age=300`).
- **Verified 2026-12-07 (live calls):**
  - **`dist` measures from the area's extent, not its centre.** `floodAreas?dist=2`
    at Westminster returns Tidal Thames areas whose centres are about 5 km away
    (consistent with the reference's "may be approximated by a bounding box"). So an
    area that contains the point is in the list, and Undercroft queries at the centre of the point's 250 m grid cell
    (to share cache entries) without missing one.
  - **`/floods` keeps withdrawn warnings.** Level 4 ("Warning no longer in force")
    items stay in the list for a while. Undercroft treats only levels 1 to 3 as in
    force.
  - **Polygon links are `http://` and 301 to `https://`.** The `@id` and `polygon`
    URLs say `http://`. The boundary is
    `GET /id/floodAreas/{notation}/polygon`, built from the notation (which is
    letters, digits, `-` and `_`).
  - **A boundary is a GeoJSON `FeatureCollection` with one feature** whose geometry
    is a `Polygon` or `MultiPolygon` (WGS84, 5 decimal places) and whose properties
    are the area's code and names. 6 to 72 KB compact, 25 to 400 KB as sent
    (pretty-printed). An unknown area answers an HTML `404`, not JSON.
  - **A `/floods` item** carries `floodAreaID` and a nested `floodArea.notation`
    (the same code), `severityLevel` (an integer), `message`, `isTidal` and three
    times (`timeRaised`, `timeSeverityChanged`, `timeMessageChanged`) in UK local
    time with no offset (Undercroft converts them to RFC 3339 in UTC). A `/floodAreas` item has `notation`, `label`, `lat`,
    `long`, `riverOrSea` and `polygon`, but no severity.
  - **Bad parameters** (`lat=abc`) answer `400`. A point in Cardiff still
    answers `200`, so jurisdiction is Undercroft's job.
  - **The EA asks for common request patterns** (`/id/floods` with no filter) for
    the best cache hits. Undercroft uses `lat`, `long` and `dist` instead, which
    the reference documents as supported, and shares entries through the 250 m grid.
- **Verified 2026-12-08 (recording the 2.7 contract scenarios):**
  - **A filtered list can be very slow on a miss in the EA's own cache.**
    `/id/floods?lat=&long=&dist=5` took 4.6 s for Westminster and 27 s for Bath on
    first asking, then about 0.1 s for the same URL. The client's 3 s request
    timeout turns such a miss into `UNAVAILABLE` / `TIMEOUT`: our client gives up,
    but the EA's own cache still warms, so the same URL usually answers quickly a
    little later. Seen twice in one afternoon, once by the live smoke check, which
    is why the smoke check runs twice, 30 s apart, and judges the second pass.
- **Caveats:**
  - A beta or trial service with no SLA, and not for safety-critical use. It does
    not replace the EA's own warnings.
  - England only.
  - The `dist` filter may be approximated by a bounding box.
  - Being inside a warning area does not mean the property floods, and no warning
    in force does not mean low flood risk: these are live warnings, not risk.
- **Caching:** the warnings list is kept 15 minutes; the area list and each
  boundary 7 days. If a refresh of the warnings list fails, an expired list is shown
  for at most an hour (the cache's own stale window is a week, which is far too long
  for live warnings); after that the card is `UNAVAILABLE`.
- **Attribution** (in the report's `attributions[]`, the EA's own wording): "This
  uses Environment Agency flood and river level data from the real-time data API
  (Beta)".
- **Licence:** OGL, with the EA attribution sentence required.
- **Docs:** https://environment.data.gov.uk/flood-monitoring/doc/reference

## Environment Agency — Flood Map for Planning and NaFRA2 (long-term risk)

This is **not** the same thing as live warnings. NaFRA2 (the national flood risk
assessment) was published 28 Jan 2025, and Flood Map for Planning was rebuilt from it
on 25 Mar 2025. All of these are OGC API Features collections (GeoServer) on the Defra
Data Services Platform, under
`https://environment.data.gov.uk/geoservices/datasets/<dataset id>/ogc/features/v1/collections/<collection>/items`.

- **Flood Zones 2/3** (dataset `04532375-a198-476e-985e-0579a0a11b47`, collection
  `Flood_Zones_2_3_Rivers_and_Sea`):
  - Fields: `flood_zone` (`FZ2` or `FZ3`), `flood_source` (`river`, `sea`, `river and
    sea`) and `origin` (e.g. `modelled`, `modelled and recorded`, `direct rainfall
    model`). Being in no polygon means Flood Zone 1.
  - Flood zones ignore defences. The FZ2 and FZ3 polygons do not nest: a point in
    Flood Zone 3 need not be inside an FZ2 polygon.
  - The old alias `https://environment.data.gov.uk/spatialdata/flood-map-for-planning-flood-zones/ogc/features/v1/…`
    still answers, but its links point at the `geoservices/datasets/…` form above.
- **Risk of flooding from rivers and sea (RoFRS)** (dataset
  `96ab4342-82c1-4095-87f1-0082e8d84ef1`, collection `rofrs_4band`):
  - `risk_band`: `High` (≥ 3.3% a year), `Medium` (1–3.3%), `Low` (0.1–1%) or
    `Very low` (< 0.1%). `Very low` areas are real polygons (e.g. behind Hull's
    defences). Bands account for defences.
- **Risk of flooding from surface water (RoFSW)** (dataset
  `b5aaa28d-6eb9-460e-8d6f-43caa71fbe0e`, collection `rofsw`):
  - `risk_band`: only `High`, `Medium` and `Low`. Outside every polygon is what the
    EA calls very low risk.
  - `confidence` (and `shape_length`, `shape_area`) are null throughout (checked
    December 2026).
- **Querying:**
  - `bbox=minLon,minLat,maxLon,maxLat` in CRS84; responses are GeoJSON in CRS84
    (`Content-Crs` says so), stored in EPSG:27700.
  - The `crs` and `bbox-crs` parameters are honoured, so we set both to
    `http://www.opengis.net/def/crs/OGC/1.3/CRS84` explicitly and refuse
    any other `Content-Crs`. Asking for `EPSG:4326` still returns longitude first
    (checked December 2026), so axis order cannot be trusted from the CRS name alone.
  - Every feature carries a GeoJSON `bbox` member (its envelope, in the response
    CRS). We check that it covers the query point, which catches swapped axes.
  - Paging must add up: features are deduplicated by `id`, and the distinct count
    must equal `numberMatched`, which must not change between pages.
  - **The `bbox` filter matches feature envelopes, not shapes.** Features are large
    national tiles (MultiPolygons of up to hundreds of parts and ~400 KB each), so a
    2 m box in Tewkesbury returns Flood Zone 2 and 3 polygons and High, Medium and Low
    bands at once. Test point-in-polygon on every returned feature.
  - Paging is `limit` and `startIndex`, with `numberMatched` and a `next` link.
    A point box matched 0–15 features in every place tried.
  - Property filters such as `?risk_band=High` are silently ignored, and `/queryables`
    is not served.
  - Point queries answer in 0.2–0.5 s with bodies up to about 1 MB.
- **Also available:**
  - depth-band variants of both NaFRA2 layers (`rofrs_4band_0_2m_depth` …
    `_1_2m_depth`, `rofsw_0_2m_depth` …)
  - Flood Zones plus climate change
  - reservoir flood extents, National Coastal Erosion Risk Mapping (NCERM) and
    historic landfill: see [the next section](#environment-agency--historic-landfill-reservoir-flood-extents-and-ncerm)
- **Caveats:**
  - The datasets' descriptions say they are "not suitable for identifying whether an
    individual property will flood" (RoFSW: "not to be used at property level"; Flood
    Zones: "not suitable for showing whether an individual property is at risk").
    Show this on every card.
  - Formats and schemas changed during the NaFRA rollout, so parse defensively.
- **Rate limit:** none published.
- **Licence:** OGL. Each dataset's attribution statement is "© Environment Agency
  copyright and/or database right 2025. All rights reserved." Address-linked layers
  carry OS terms; we only use the polygon layers.
- **Guidance:** https://www.gov.uk/guidance/updates-to-national-flood-and-coastal-erosion-risk-information

## Environment Agency — historic landfill, reservoir flood extents and NCERM

Three more datasets on the same Defra Data Services Platform, read by PR 4.4. They
share the Flood Map for Planning's quirks (the OGC API `bbox` matches feature
**envelopes**, so containment and distance are tested locally; paging must add up;
when a page has neither `numberMatched` nor a `next` link, a full page of 25 is
followed by another request and only a short page ends the read),
with the differences below. Checked live in December 2026.

- **Historic landfill sites** (dataset `7a955570-d465-11e4-a37c-f0def148f590`,
  collection `Historic_Landfill_Sites`, OGC API Features):
  - 19,853 polygons (mostly digitised from 1:10,000 maps, some a buffer drawn round a
    point: `buff_point` is `Yes` for 962 of them), storage CRS EPSG:27700, served as CRS84. Fields include
    `hld_ref`, `site_name`, `site_add`, `firstinput`, `lastinput` (dates like
    `1937-01-01Z`), waste flags `inert`, `industrial`, `commercial`, `household`,
    `special`, `liqsludge`, `wasteunk` (`Yes` or null), and the licence fields
    `lic_hold`, `licholdadd`, `siteopname`, `siteopadd`.
  - We query a 250 m box around the point (read as `bbox`, CRS84), then keep the sites
    whose boundary is within 250 m by geodesic distance (zero when the point is on the
    site). Cold answers took up to 2 s, bodies a few KB.
  - **Licence: not OGL.** The dataset is under the
    [Environment Agency Conditional Licence](https://www.gov.uk/government/publications/environment-agency-conditional-licence/environment-agency-conditional-licence),
    which is OGL-like (commercial use allowed, attribution required) but the dataset's
    abstract adds two conditions:
    1. "this Licence has a limited duration of one year at the end of which it will
       terminate automatically without notice" (the standard wording says perpetual);
    2. the data holds personal data (individuals, or sites run by an individual or
       partnership), and the user is responsible for compliance with data protection law.
    So: **we never return the licence holder or operator fields** (`lic_hold`,
    `licholdadd`, `siteopname`, `siteopadd`), only the site's name, address, dates and
    waste types; and **the licence's term needs renewing or confirming with the EA
    before launch** (an open question for the project owner, not something the code can
    settle). Note that `site_name` and `site_add` can themselves identify a site run
    by an individual (a farm, a named yard), so the name and address we do return are
    still potentially personal data; the data protection duty above applies to them.
  - Attribution: "© Environment Agency copyright and/or database right 2024. All rights
    reserved. Contains information © Local Authorities" (not the 2025 sentence the other
    datasets use).
  - The EA's own caveats: the EA is not the regulator for historic landfills; much of the
    data comes from a national survey in the early 1990s and may be incomplete; updated
    about every six months. A `CLEAR` card therefore says only historic landfill records
    were checked.
- **Reservoir flood extents** (Wet Day: dataset `d81646cf-37e5-4e71-bbcf-b7d5b9ca3a1c`,
  type `Reservoir_Flood_Extents_Wet_Day`; Dry Day: `c66ee97f-49d2-454e-9a19-d48a47bd22ad`,
  `Reservoir_Flood_Extents_Dry_Day`):
  - One polygon per large raised reservoir (those operating in October 2016), with
    `reservoir`, `ngr`, `llfa_name`, `undertaker`, `risk_designation` and `comments`.
    "Wet day" is failure while rivers are already in flood, which the EA calls the
    "credible worst case"; "dry day" is failure when rivers are at normal levels.
    **We read both and union them by reservoir name.** At the one place checked
    (Audenshaw) wet day held 12 reservoirs against dry day's 2, the dry ones among the
    wet, but nothing published says wet day always contains dry day, and a Defra Data
    Services Platform FAQ (seen once, not re-verified) says a wet-day scenario "has
    not been run for all reservoirs". Reading wet day alone could therefore read as
    CLEAR inside a dry-day extent. Either extent is an AMBER. If one read fails, a hit
    from the other stands as AMBER with a caveat naming the extent not checked; with no
    hit, the card is `UNAVAILABLE`, never CLEAR.
    **The undertaker is deliberately not requested, returned or cached:** small
    reservoirs can be owned by individuals, and nothing in the dataset's metadata says
    otherwise. The data gives no indication of likelihood. Quarterly updates. OGL, attribution
    "© Environment Agency copyright and/or database right 2025. All rights reserved."
  - **The OGC API cannot be used for a point query.** Each polygon is up to 12 MB of
    GeoJSON and the envelope match returns every reservoir whose extent *might* reach
    the point: a 2 m box in Manchester returned 158 MB in 43 s (others 3–170 MB,
    0.9–12 s); `resultType=hits`, `properties=`, `propertyName=` and `skipGeometry`
    are all ignored, and even an exact `filter=S_INTERSECTS(shape,POINT(lon lat))&filter-lang=cql2-text`
    (the geometry property is `shape`; plain `INTERSECTS` is a 400) returns the 12 whole
    polygons, 98 MB.
  - **So we use the same server's WFS 2.0** at
    `/geoservices/datasets/<id>/wfs` (the `/spatialdata/reservoir-flood-extents-wet-day/wfs`
    alias answers too), `outputFormat=application/json`, `propertyName=reservoir,llfa_name,risk_designation`
    and `cql_filter=INTERSECTS(shape,SRID=4326;POINT(<lon> <lat>))`. The server does the
    containment and sends no geometry: 3 KB in 0.2–2.3 s. **Longitude first:** latitude
    first matches nothing, which would read as "no reservoir". A bad filter is an XML
    `ows:ExceptionReport` (HTTP 400 seen; a 200 is possible), so the answer must be JSON
    with `features` and `numberMatched`, and the two must agree. The server transforms
    the point from WGS84 to the storage CRS (EPSG:27700) itself, good to a few metres.
- **National Coastal Erosion Risk Mapping, 2024** (dataset
  `9fede91f-5acd-4fd2-9bd8-98153fa3c2ff`, OGC API Features; the 2018–2021 NCERM
  `87badb85-…` is retired):
  - 14 collections: `NCERM_{SMP,NFI}_{2055,2105}_{0,70,95}CC` (zones by scenario, epoch
    and climate allowance) and `NCERM_Ground_Instability_{Zone,Recession}`. `SMP` is
    "shoreline management plans delivered", `NFI` "no further intervention" (defences
    not maintained); 2055 is the medium term, 2105 the long term; `0CC` is present-day
    sea level, `70CC` and `95CC` the UKCP18 RCP8.5 70th- and 95th-percentile
    allowances. All distances are cumulative metres (e.g. `smp2055_0`, `nfi2105_0`).
  - Other fields: `frontageid`, `smp_no`, `smp_name`, `smp_pu`, `def_type` (defence
    type), `maxoverlap`, `published`, and for `SMP` the policies `mt_smp`, `mt_smp_int`,
    `lt_smp`, `lt_smp_int`. MultiPolygons with a z of 0 on every position. Answers
    0.1–0.4 s, 3–9 KB.
  - We read the four `0CC` collections (`SMP`/`NFI` × 2055/2105). RED is inside the 2055
    `SMP` zone; AMBER is inside the 2105 `SMP` zone, or either `NFI` zone. The 70 and 95
    percentile collections and ground instability are not read (follow-up), and the cards
    say so. OGL, attribution "© Environment Agency copyright and/or database right 2025.
    All rights reserved."
  - The EA's warnings: for guidance only, cannot give details for an individual property,
    does not show the precise future shoreline, and erosion may be faster or slower.

## Natural Resources Wales and SEPA — devolved flood maps

Wales and Scotland have their own flood maps, so they get their own sources (`NRW_FLOOD`,
`SEPA_FLOOD`) instead of branches inside the EA's. Each covers only its own country
(`coverage::WALES`, `coverage::SCOTLAND`), so the jurisdiction map and the banners stay
accurate: the EA's flood sources are out of jurisdiction in Wales and Scotland, NRW's and
SEPA's are out of jurisdiction everywhere else, and Northern Ireland stays out of
jurisdiction for all of them.

They emit the same card ids as the EA's long-term flood cards, `flood.rivers-sea` and
`flood.surface-water`, so a client reads one shape in every country, and they share the
`flood.zone` stand-in id (the engine drops the stand-ins of the sources that do not cover the
country). Neither has Flood Zones, so a Welsh or Scottish report has no `flood.zone` card of
its own: the EA's out-of-jurisdiction one stays in the report.

Severity follows 2.4: **High → RED, Medium → AMBER, Low or nothing mapped → CLEAR** (with the
open-data caveat). The words are each agency's own, and what they mean in annual chance differs
(see below), so each card says which chance it means. The worst band over every layer that holds
the point decides, and a layer that could not be read is never taken to be clear: the card is
`UNAVAILABLE` unless a layer that was read already says Medium or High, when the rating stands
with a caveat that the unread layer might be worse.

### NRW Flood Risk Assessment Wales (FRAW)

- **Service:** DataMapWales' GeoServer WFS 2.0.0,
  `https://datamap.gov.wales/geoserver/ows`, workspace `inspire-nrw` (checked December 2026).
- **Layers** (all `MultiSurface`, stored in EPSG:27700):

  | Layer | Card | Geometry property |
  | --- | --- | --- |
  | `NRW_FLOOD_RISK_FROM_RIVERS` | `flood.rivers-sea` | `geom` |
  | `NRW_FLOOD_RISK_FROM_SEA` | `flood.rivers-sea` | `geom` |
  | `NRW_FLOOD_RISK_FROM_SURFACE_WATER_SMALL_WATERCOURSES` | `flood.surface-water` | `fme_geometry` |

  The geometry property differs between layers, and the filter must name it.
- **Fields:** `risk` is `High`, `Medium` or `Low` (`risk_cy` is the Welsh; the surface water
  layer has none), `mm_id` names the model, `pub_date` is a date (`2026-11-26`) on rivers and
  sea and a dateTime on surface water.
  Anything else in `risk` makes the card `UNAVAILABLE`.
- **Bands** (NRW's metadata): High is a greater than 1 in 30 (3.3%) chance a year. Medium is
  1 in 100 (1%) to 1 in 30 for rivers and surface water, and 1 in 200 (0.5%) to 1 in 30 for the
  sea. Low is 1 in 1,000 (0.1%) to 1 in 100 for rivers and surface water, and 0.1% to 0.5% for
  the sea. Flood defences are taken into account "where we have information". The bands are
  "onion skins" with no overlap (a point in a High polygon is in no Medium or Low one).
- **Querying:**
  - `GetFeature` with `outputFormat=application/json`, `srsName=CRS:84`, `count=500` and
    `cql_filter=INTERSECTS(<geometry>,SRID=4326;POINT(<lon> <lat>))`. That is an exact
    geometry test on the server, not an envelope match.
  - **Longitude first.** `POINT(lat lon)` is not an error: it matches nothing, which would
    read as "no risk". The GeoJSON comes back as longitude, latitude.
  - The geometry is read back, because the point is tested against it again locally (a
    feature that does not hold the point, or lies nowhere near it, is an error). A point query
    in Cardiff returns 30–60 KB and answers in 0.2–0.5 s. **Polygon size, measured across
    Wales (December 2026):** NRW's polygons are cut into pieces, unlike SEPA's. Samples of
    100 features at a time from the Severn (Newtown to Welshpool), Dee, Usk, Wye, Towy and
    Teifi valleys, the Severn estuary coast and the Cardiff and Newport surface water layer
    (about 900 polygons) had a largest geometry of 144 KB (rivers 102–137 KB, sea 88 KB,
    surface water 144 KB, equal sizes recurring), with 100 features answered in 0.4–0.9 s
    (up to 2.7 MB). One point meets one polygon per layer (the bands do not overlap), so a
    point's three layers come to well under 1 MB, far inside the 4 s timeout and 25 MB body
    limit. This is a sample, not the layer's maximum: a larger polygon would make that
    layer, and its card, `UNAVAILABLE` rather than wrong. If that is seen, ask for
    `propertyName=risk,mm_id,pub_date` and rely on the server's filter and the canaries, as
    SEPA does. `propertyName` without the geometry property drops geometry.
  - The answer carries `numberMatched` and `numberReturned`; the count must equal the features
    sent, and with no count a full page (500) is an error, never the whole answer.
  - A WFS exception report (XML, or JSON with `exceptions`) has no `features`, so it cannot
    pass for an empty answer, whatever its HTTP status. A bad parameter answers HTTP 400.
- **Not used:**
  - *Flood Map for Planning* (`NRW_FLOODZONE_RIVERS_SEAS_MERGED`, `…_RIVERS`, `…_SEAS`,
    `…_SURFACE_WATER_AND_SMALL_WATERCOURSES`; `risk` is `Flood Zone 2`/`Flood Zone 3`). NRW's
    dataset page (updated 16 September 2026) says the new TAN 15 and the Flood Map for Planning
    are **suspended** pending a further consultation, so these zones are not yet the planning
    designation, and they include a climate change allowance, so they would not be comparable
    with the likelihood cards. The map still in force for planning is the Development Advice
    Map, which this WFS does not list.
  - FRAW's *Risk Level Under Review* layer, and the NRW climate change layers.
- **Caveats on every card:** NRW's: "The flood mapping is based on areas at risk of flooding
  and is not specific to individual properties." FRAW has no official status for planning.
  Unmapped areas can still flood.
- **Rate limit:** none published. **Cache:** 30 days (the layer group was published 21 May 2026 and its newest features dated 26 November 2026).
- **Licence:** OGL v3.0. Attribution (the statement on the FRAW layer group's metadata page, shown
  as one attribution): "Contains Natural Resources Wales information © Natural Resources Body for
  Wales and database right. All rights reserved." followed by the FEH/UKCEH and Ordnance Survey
  statements,
  as NRW words it. One change: NRW's statement says "© Wallingford HydroSolutions Limited" with the
  current year after it (2026 in December 2026), and the year is left out here so that it does not
  go stale.
- **Metadata:** https://datamap.gov.wales/layergroups/inspire-nrw:FloodRiskAssessmentWales

### SEPA flood maps

- **Service:** `https://map.sepa.org.uk/server/rest/services/Open/Flood_Maps/MapServer`
  (ArcGIS 11.5, native EPSG:27700, `maxRecordCount` 2000).
- **Layers used** (each is one hazard at one likelihood; the `minScale` of 85,000 only affects
  drawing, not `query`):

  | Layers | Hazard | Card |
  | --- | --- | --- |
  | 0, 1, 2 | River, High / Medium / Low | `flood.rivers-sea` |
  | 6, 7, 8 | Coastal, High / Medium / Low | `flood.rivers-sea` |
  | 3, 4, 5 | Surface water and small watercourses, High / Medium / Low | `flood.surface-water` |

  Layers 9–11 (Future Flood Maps: river, coastal and surface water at Medium likelihood plus
  climate change) are not read.
- **Bands** (from the service's own descriptions): High is a **10 year** return period (a 10%
  chance a year), Medium 200 years (0.5%), Low 1,000 years (0.1%). Each layer is the extent of a
  flood of that likelihood, so the extents nest: a point in High is also in Medium and Low.
  These are not the EA's or NRW's thresholds: SEPA's High (1 in 10) covers less than their
  High (more than 1 in 30), and SEPA's Medium (0.5%) is AMBER where the EA's Low (0.1%–1%) is CLEAR.
- **Fields:** `PROB` (`H`, `M`, `L`), `SOURCE` (`River` on layers 0–2, `Surface Water` on 3–5,
  `Coastal` on 6–8; checked on all nine in December 2026), `SCENARIO` (`Present Day`), `BAND_DESC` (`Appropriate`:
  the only value the open service holds), `GRIDCODE`, `VERSION` (`v3_0`), `ISSUE_DATE` (epoch
  milliseconds, null on some surface water polygons) and, except for the coastal layers,
  `REFERENCE`. A feature whose `PROB` is not its layer's band, whose `SOURCE` is not its layer's hazard (so
  SEPA renumbering its layers cannot make an inland point read a coastal layer as clear), or
  whose `SCENARIO` is not `Present Day`, makes the card `UNAVAILABLE`.
- **Querying:**
  - `layer/query` with `f=json`, `geometry={"x":<lon>,"y":<lat>,"spatialReference":{"wkid":4326}}`,
    `geometryType=esriGeometryPoint`, `inSR=4326`, `spatialRel=esriSpatialRelIntersects`,
    `outFields=*` and `returnGeometry=false`. `x` is longitude. Latitude first matches nothing,
    silently.
  - **No geometry is fetched.** One surface of a single Low river extent at Perth is 25 MB of
    GeoJSON (4.5 s). ArcGIS intersects the point with the real polygon, not its envelope (a
    point inside a polygon's envelope but outside it returns nothing; checked December 2026), so
    there is no envelope match to correct. Without geometry, an empty answer cannot be told from
    swapped axes except by the recorded fixtures and the nightly smoke canary (`FK7 7LF`).
  - **Errors come back with HTTP 200:** `{"error":{"code":400,"message":"Failed to execute
    query."}}` (and `{"error":{"code":404,"message":"Layer not found"}}`). They are errors here.
  - A long answer is cut off with `"exceededTransferLimit": true`; that is an error too, never a
    shorter answer.
  - Point queries answer in 0.1–1.3 s. A Scottish report asks nine layers (six for rivers and
    sea, three for surface water), each cached on its own for 30 days.
- **Caveats on every card:** SEPA's terms for its flood maps say they are "indicative and of a
  strategic nature" and that "it is inappropriate for these Flood Maps to be used to assess flood
  risk to an individual property". SEPA leaves out areas where its confidence is too low or where
  it has no data, so an unmapped area can still flood.
- **Rate limit:** none published. **Cache:** 30 days (the maps were revised 25 February 2025).
- **Licence: to be confirmed by the owner before launch.** The service says "©SEPA 2025; this
  SEPA product is licensed under the Open Government Licence version 3.0", which is the
  attribution used. But the terms for SEPA's flood map *viewer*
  (https://www.sepa.org.uk/flood-map-help-pages/terms-conditions/) say the maps are for personal
  use only and cannot be used for "any commercial, business, professional or other income
  generating purpose", or for derived products. The service's own wording is OGL; the two do not
  agree about who may reuse the data. The service also points to an attribution statements PDF
  (`…/media/5zidnja5/sepa_flood_maps_data_attribution_statements.pdf`) that answers 404, so any
  longer per-dataset statement is not shown.

## data.police.uk

- **Endpoints:**
  - `GET https://data.police.uk/api/crimes-street-dates` lists the months available.
  - `GET /api/crimes-street/all-crime?lat=&lng=&date=YYYY-MM` returns crimes within a
    **1-mile radius**.
- **History:** 36 months; currently **2023-10 to 2026-09**, about a 2–3 month lag.
  Leaving out `date` returns only the **latest** month, so 12 months means 12 calls.
- **Polygon queries:** `poly=` via POST is possible, but returns 503 if the area holds
  more than 10,000 crimes, and GET URLs fail beyond 4,094 characters. The 503 is an
  empty body (`content-length: 0`), the same as for an outage, so the two cannot be told
  apart.
- **Response shape (checked December 2026):**
  - `crimes-street-dates` is a list of `{"date": "2026-09", "stop-and-search": [forces…]}`,
    newest first. The forces are about stop and search, not crimes, so they are ignored.
  - `all-crime` is a list of crimes with `category` (slug, e.g. `violent-crime`),
    `month`, `location` (latitude and longitude as **strings**), `outcome_status`
    (`null` or `{"category", "date"}`) and `id`. The list is **sorted by category**, so
    a prefix of it is not a sample.
  - A date the API does not have (`2026-13`, `2020-01`, a future month) is **404**; a
    malformed query is **400**. Neither has a JSON body worth reading.
  - Anti-social behaviour never has an outcome (`outcome_status: null`). Outcome
    categories seen: `Under investigation`, `Awaiting court outcome`, `Investigation
    complete; no suspect identified`, `Unable to prosecute suspect`, `Local resolution`,
    `Further investigation is not in the public interest`, `Action to be taken by
    another organisation`, `Offender given a caution`, `Suspect charged as part of
    another case`, and two that are **not outcomes at all**: `Status update
    unavailable` and `Court result unavailable` (107 of 240 trimmed Belfast crimes, where
    PSNI sends no updates, and 20 and 15 of 480 Bath ones). There is
    no category called "no further action"; Undercroft counts the five "no suspect /
    unable to prosecute / not in the public interest" outcomes as NFA, and divides by
    cases with a known result: not those still in progress (`Under investigation`,
    `Awaiting court outcome`) and not the unknown ones (those two, or any outcome
    reading "… unavailable"). The unknown count is on the card (`outcomes.unknown`) so
    a share of known results is never read as a share of all.
- **Size and speed:** a town cell is 500–1,500 crimes a month (Bath 576, Belfast 1,528) and
  answers in 0.2–0.8 s. Central London answers in **4–7 s** with 4,000+ crimes a month.
  No point query near 10,000 crimes has been seen, so only the polygon limit is confirmed.
- **Rate limit, measured:** the documented 15 req/s (burst 30) is not what a single client
  gets. From one address in December 2026, steady spacing of 4 requests a second was clean
  for 12 requests, but 5 a second, a burst of 5 or more, or 3 at a time repeated every
  0.3 s, drew **429** with `Retry-After: 30` and a JSON body
  `{"error": "too_many_requests", "retry_after": 30}`. A bucket of 4 a second with no
  burst drew one 429 in 13; 3 a second with no burst was clean in three runs, so
  Undercroft uses **3 requests a second, burst 1**, shared by every report. A cold
  report is 13 requests, so about 4 s of pacing, and two cold reports at once want more
  tokens than one report's deadline allows, so a report shows the months it counted
  (named, and never as a 12-month figure) instead of failing. After a 429, every report
  stays away until its `Retry-After` (30 s).
- **3 a second is not always clean when sustained (verified 2026-12-08).** Recording
  the 2.7 scenarios one postcode after another sent 60 requests in 21 s (about 2.9 a
  second, no burst, nothing else running) and drew one **429** at about the 45th. So
  the limit is likely a window quota as well as a rate, though its size is unknown.
  One report's 13 requests stay well inside it; `cargo xtask fixtures record` pauses
  20 s between postcodes and refuses to save any 429.
- **Some forces leave months empty or nearly so (verified 2026-12-08).** Around
  Tewkesbury (GL20 5SL, Gloucestershire Constabulary), Oct 2025 to Jan 2026 each had
  dozens of crimes, then Mar, Jun, Aug and Sep 2026 returned `[]` and Feb, Apr, May
  and Jul 2026 one or two crimes each: an upstream publishing gap, not a quiet town.
  The card's empty-month caveat names the four empty months; the near-empty ones are
  not flagged, so the 12-month total reads lower than the area's crime. A force or
  LSOA baseline (4.3) is the better check.
  - **Update (verified 2026-12-11):** the API now returns 57 crimes for that cell in
    Mar 2026, and the bulk archive has Tewkesbury crimes in every month. What remains
    is a real drop in Gloucestershire's force total from Feb 2026 (Mar 2026: 2,452,
    against about 4,600 a year earlier). The 4.3 gap check flags Tewkesbury's thin
    months (Mar and Sep 2026 in the October 2026 archive).
- **Month data is cached per 250 m grid cell**, with the API asked at the cell's centre.
  The 1-mile circle is therefore centred up to about 180 m from the property.
- **Attribution:** none is stated beyond the OGL; Undercroft shows "Contains public sector
  information from data.police.uk licensed under the Open Government Licence v3.0."
- **Coverage:** England, Wales and Northern Ireland (PSNI). **Police Scotland is
  absent**; an Edinburgh query returns `[]`. Treat Scotland as `OUT_OF_JURISDICTION`,
  never as zero crime.
- **Bulk archive (verified 2026-12-11, used from 4.3):**
  - `https://data.police.uk/data/archive/latest.zip` answers **302** to the current
    release on S3, e.g. `https://policeuk-data.s3.amazonaws.com/archive/2026-10.zip`.
    A HEAD gives its size (1.7 GB for 2026-10) and its MD5 in `x-amz-meta-md5`, which
    Undercroft checks. The release is named by its newest month.
  - It holds **36 months** (2023-11 to 2026-10), each a folder `YYYY-MM/` of
    `YYYY-MM-<force>-street.csv`, `-outcomes.csv` and `-stop-and-search.csv`.
    Undercroft loads the street files of the latest 24 months only.
  - Street CSVs: UTF-8, no byte order mark, CRLF. Columns `Crime ID, Month,
    Reported by, Falls within, Longitude, Latitude, Location, LSOA code, LSOA name,
    Crime type, Last outcome category, Context`. The crime type is the label (e.g.
    "Violence and sexual offences"), not the API's slug (`violent-crime`); the last
    outcome is the same text as the API's `outcome_status.category`, and empty for
    anti-social behaviour. LSOA codes are **2021** codes.
  - **The archive matches the API.** For the Tewkesbury cell in Mar 2026, the
    archive's crimes within 1,609.344 m (geodesic) of the cell's centre were the
    API's 57 exactly, category by category and outcome by outcome.
  - 11.8 million street crimes in 24 months; 2.5 GB in PostGIS with its GiST index.
  - **Forces missing from it:**
    - **Greater Manchester Police publishes nothing**, in the archive or the API
      (Manchester queries return `[]`). 1,068 English LSOAs have no crime at all in
      the October 2026 archive, and the rest of Greater Manchester's appear only
      through other forces' stray crimes. Undercroft marks every month of an area
      whose usual month is under 30 crimes as a gap, and a property whose own LSOA
      has no crime, or a gap in every month, gets a card that says its crime is
      missing, not zero.
    - **British Transport Police** has only 15 of the 36 months (none after
      2025-01). Undercroft leaves BTP out of the baselines.
    - **Nottinghamshire and South Wales** are missing 2026-10, so their LSOAs have
      a gap in the latest year and are not ranked until the next release (0 of 693
      and 0 of 820 ranked).
    - **Forces with thin months, so wholly unranked in the October 2026 archive:**
      - **Northumbria** (0 of 929 LSOAs ranked): about 4,500 crimes in Jan 2026
        and 8,600 in Feb 2026, against about 13,000 to 14,000 in its other months.
      - **Gloucestershire** (0 of 394): about 4,300 to 4,600 a month to Jan 2026,
        then 2,400 to 3,700 from Feb 2026, so every district has at least one gap
        month in the latest year.
    - **Gaps are judged per home force.** An LSOA's gaps are those of the force
      and district with most of its crimes. A neighbouring force's few crimes in
      it are counted but not judged for gaps: judged, their small numbers would
      make every month a gap and leave every border LSOA unranked. A month the
      neighbouring force left out is therefore not seen.
    - **Northern Ireland** rows have no LSOA code or name: PSNI crimes are counted
      around a point, but NI has no LSOA baseline.
- **Licence:** OGL.

## OS Open UPRN and ONSUD (bulk)

Loaded by `undercroft ingest os-open-uprn` and `undercroft ingest onsud` (PR 3.1).

- **OS Open UPRN**
  - **Download:** the OS Downloads API, no key needed.
    `GET https://api.os.uk/downloads/v1/products/OpenUPRN/downloads` lists each
    file with `md5`, `size`, `url`, `format`, `area` and `fileName`. The CSV is
    `…/downloads?area=GB&format=CSV&redirect`, which redirects to the file.
  - **Archive:** `osopenuprn_<YYYYMM>_csv.zip` holds `osopenuprn_<YYYYMM>.csv`,
    `licence.txt` and `versions.txt`.
  - **CSV:** UTF-8 with a byte order mark, CRLF line endings. Header
    `UPRN,X_COORDINATE,Y_COORDINATE,LATITUDE,LONGITUDE`: eastings and northings to
    2 decimal places, latitude and longitude to 7. No address text.
  - **Release 2026-10** (extracted 25 Sep 2026, verified 2026-12-08): 620 MB zipped,
    2.28 GB unzipped, 41,712,217 rows. Every point fell inside GB bounds (latitude
    49.87 to 60.86, longitude −8.60 to 1.76).
  - Great Britain only, refreshed about every 6 weeks.
  - **Licence:** OS OpenData, under the OGL. Attribute "Contains OS data © Crown
    copyright and database right <year>". The archive's own `licence.txt` words it
    "Contains Ordnance Survey data © Crown copyright and database right 2026" and
    points at http://os.uk/opendata/licence.
- **ONSUD (ONS UPRN Directory)**
  - Links each UPRN to its postcode and statistical geographies (LSOA21 etc.).
  - **Download:** the `ONSUD_LATEST` item on the ONS Open Geography Portal, which
    is ArcGIS Online item `9beb2361978146f8ac85da18d21ee266`.
    - Metadata: `GET https://www.arcgis.com/sharing/rest/content/items/<id>?f=json`
      gives `name` (`ONSUD_LATEST.zip`), `size` and `modified`. There is **no
      checksum**, so only the size can be verified.
    - File: `GET …/content/items/<id>/data`.
    - Each release also gets an item of its own, titled "ONS UPRN Directory
      (<Month YYYY>) (Epoch <n>)".
  - **`modified` is not the release date.** On 2026-12-08 the item said it changed
    on 20 Nov 2026, but it still held the September 2026 release (epoch 128).
    Undercroft reads the release from the data file names instead.
  - **Archive:** about 1.1 GB zipped and 10.9 GB unzipped.
    - `Data/ONSUD_E<epoch>_<MON>_<YYYY>_<region>.csv`: 11 regional files (EE, EM,
      LN, NE, NW, SC, SE, SW, WA, WM, YH). Older releases have no `E<epoch>_`.
      Undercroft refuses an archive that lacks any of the 11.
    - `Documents/`: code lists. `User Guide/`: the user guide (PDF and ODT).
  - **CSV:** UTF-8 with a byte order mark, CRLF line endings, 30 columns: `UPRN`,
    `GRIDGB1E`, `GRIDGB1N`, `PCDS`, then statistical areas including `OA21CD`,
    `LSOA21CD` and `MSOA21CD`, ending with `IMD25IND`.
    - Most column names carry their geography's year (`LAD26CD`, `CTY26CD`) and
      change between releases, so Undercroft finds `UPRN`, `PCDS` and `LSOA21CD`
      by name.
    - In Scotland, `LSOA21CD` holds 2022 data zones (`S01…`).
  - **Postcodes are current ones only.** The user guide says each release
    "contains postcodes as included in" one Code-Point Open release (May 2026 for
    the September 2026 release), and that `PCDS` is null when the postcode is not
    in Code-Point Open. Code-Point Open lists live postcodes only, so a terminated
    postcode has no UPRNs, and a new one appears only months later. The UPRNs, by
    contrast, "include both current and previous UPRNs".
  - **Gaps:** some UPRNs have no postcode (534,569 across GB, 1.3%).
    Undercroft keeps them with a NULL postcode. A postcode can straddle LSOAs:
    BA1 1LN has 23 UPRNs in E01014370 and 4 in E01014371.
  - **Strict rows.** Undercroft checks every `PCDS` is a valid postcode. One bad
    postcode (or UPRN) anywhere fails the whole ONSUD load, naming the file and
    line, and the old release stays live.
  - **Release September 2026, epoch 128** (verified 2026-12-08): 41,593,127 rows
    and 1,735,815 distinct postcodes. 8,553 of its UPRNs are not in OS Open UPRN
    2026-10, so `postcode_uprns` returns those without a point.
  - Refreshed every ~6 weeks.
  - This is the free way to list UPRNs for a postcode.
  - **Licence:** OGL, under the ONS terms for UPRN products
    (https://www.ons.gov.uk/methodology/geography/licences). All four attributions
    are required:
    - Contains OS data © Crown copyright and database right <year>
    - Contains Royal Mail data © Royal Mail copyright and database right <year>
    - Contains GeoPlace data © Local Government Information House Limited
      copyright and database right <year>
    - Source: Office for National Statistics licensed under the Open Government
      Licence v.3.0
- **No free source returns full address text for every UPRN.** OS Places and OS GB
  Address are premium. Addresses for the picker come from EPC, which covers only
  properties that have a certificate.
- **Use (3.3):** `?uprn=` reports look the UPRN up in `postcode_uprns` (ONSUD) for the
  requested postcode, then `uprn_point` (OS Open UPRN). The address picker lists
  every ONSUD UPRN in the postcode. Both add the attributions of the loaded releases.

## EPC (Get energy performance of buildings data)

- **Service change:** the old `epc.opendatacommunities.org` now 301-redirects to the
  new service, including its API paths.
- **API:** `https://api.get-energy-performance-data.communities.gov.uk`, GET only.
  - Header: `Authorization: Bearer <token>`. The token comes from your account page
    after signing in with GOV.UK One Login. An unauthenticated call returns 403.
  - `GET /api/domestic/search` (verified live, December 2026):
    - Parameters: `postcode` (any case or spacing), `uprn` (zero-padded to 12
      digits; unpadded works too), `address`, `council[]`, `constituency[]`,
      `efficiency_rating[]`, `date_start`, `date_end`, `current_page` (from 1),
      `page_size` (1–5000, default 5000). Both `postcode` and `uprn` given: the
      UPRN wins.
    - Returns `{ "data": [...], "pagination": { totalRecords, currentPage,
      totalPages, nextPage, prevPage, pageSize } }`. Each entry is a **summary**:
      `certificateNumber`, `addressLine1`–`addressLine4` (often null), `postTown`,
      `postcode`, `council`, `constituency`, `currentEnergyEfficiencyBand`,
      `registrationDate`, `uprn`, `schemaType`.
    - **No coordinates**, and **no `uprn_source`** (only the full certificate says
      where a UPRN came from).
    - `uprn` is a JSON number, or **null** (about 1 in 12 certificates).
    - **Every certificate ever lodged is listed**, not the latest per property (one
      UPRN had four, 2010 to 2026), so pick the latest by `registrationDate`.
    - The same UPRN can appear under different addresses ("Flat 1, 6 X Street" and
      "Flat 1, 8A X Street"): the address-matching problem below, seen in the wild.
    - Errors use `{ "data": { "error": "..." } }`:
      - **404 "No certificates could be found for that query"** for a valid postcode
        or UPRN with none. This is "no certificates", not a failure.
      - 400 for a malformed postcode or UPRN, a `page_size` over 5000, or a
        `current_page` past the last (even page 2 of 1).
      - **403, with a plain-text body** ("Access denied. Bad authentication
        header."), for a missing or wrong token. It comes from CloudFront, not the
        API.
  - Also `/non-domestic`, `/display`, delta feeds, and bulk full-load files.
- **Rate limit:** 6,000 requests per 5 minutes per IP and token; 429 when exceeded.
  The responses carry **no rate-limit or `Retry-After` headers** (checked on 200s
  and 4xxs; a 429 was not provoked), so the client paces itself: 5,000 per 5
  minutes, bursts of 50. Responses are `cache-control: no-store`.
- **Data gotchas:**
  - **`LMK_KEY` was replaced by `certificateNumber` in March 2026**, and old keys
    can't be mapped to the new ones.
  - Many **UPRNs are address-matched**, not entered by the assessor (see
    `UPRN_SOURCE`). They can change and must not be treated as definitive. Mark them
    lower confidence.
  - Certificates are valid for 10 years. Older ones may not reflect the property now.
  - **EPC reform:** four new headline metrics (energy cost, fabric, heating system,
    smart readiness), with the old band kept for comparison. Launch was pushed back
    to **the second half of 2027**. Design the model so these can be added.
- **Policy context** (checked against GOV.UK on 8 Dec 2026, PR 3.4):
  - Source: "Improving the energy performance of privately rented homes: government
    response", published 21 Jan 2026
    (https://www.gov.uk/government/consultations/improving-the-energy-performance-of-privately-rented-homes-2025-update/outcome/improving-the-energy-performance-of-privately-rented-homes-government-response-html).
    It applies to **England and Wales** (the power is reserved to the UK Government).
  - The private rented sector minimum becomes **EPC C for all tenancies from
    1 Oct 2030** (the 2020 proposal's earlier date for new tenancies was dropped), with a
    landlord spending cap of **£10,000** per property over 10 years.
  - **It is not law yet.** The response says the changes "will be subject to
    Parliamentary approval" (an Act, then a statutory instrument, aiming to come into
    force in 2027). Cards word it as planned and subject to parliamentary approval.
  - **Until then the minimum is still EPC E** (landlord guidance, last updated
    5 May 2026, still gives E and a £3,500 cap). Band F and G are below it today
    (exemptions exist).
  - **The planned test is on the reformed metrics**, not the old band: a fabric
    performance standard first, then a second on either smart readiness or the heating
    system. So a certificate's old band is only an indication.
  - **Transition:** a property rated C or above on the old rating (`EER`) before
    1 Oct 2029 is treated as compliant until that certificate expires or is replaced.
    From 1 Oct 2029 a new certificate on the new metrics is needed.
  - **Validity** stays 10 years after reform.
  - **Not confirmed on GOV.UK pages:** the "second half of 2027" reform date above
    (the pages read give no date, only that a full response on the EPC reforms "will be
    published in 2026"), and the band boundaries of the new metrics.
- **Licence:**
  - OGL for everything **except address and postcode fields**. Those come under an
    OS/Royal Mail notice that allows **energy-efficiency-related purposes only**;
    other uses need an OS licence.
  - The data counts as **personal data under UK GDPR**, which makes us a data
    controller. Keep retention to the cache TTL.
  - Details: https://get-energy-performance-data.communities.gov.uk/guidance/licensing-restrictions
  - **Attribution** (`undercroft_sources::epc::attributions()`): "Contains public
    sector information licensed under the Open Government Licence v3.0." and the
    register's Ordnance Survey and Royal Mail notice for the address fields (its
    text is `epc::ADDRESS_NOTICE`). The licence asks for a copy of that notice to go
    with any address data that is shared, and lists the permitted purposes (managing
    properties with a view to promoting energy efficiency, research, promoting and
    marketing improvements, understanding energy efficiency in the sale and rental
    markets, enforcement).
  - **Decision (maintainer, PR 3.3):** the address picker shows EPC addresses. It
    counts as an energy-efficiency-related purpose: the addresses are offered to
    choose the property whose energy performance the report then shows (the report
    carries the EPC certificate card), alongside each address's band, which fits
    "understanding energy efficiency in the sale and rental markets". PR 5.6
    (privacy and licences) should revisit this. If it does not hold, the picker can
    list ONSUD's UPRNs alone.
  - **Decision (owner, 2026-12-08, PR 3.6):** the price paid source uses the EPC
    address to match HM Land Registry sale history to the chosen property. That is
    **outside** the licence's energy-efficiency purposes; the owner accepts the
    risk for this use. The address is only compared, never shown, logged or kept
    under price paid (it is read through EPC's own cache entry, so EPC's retention
    applies). PR 5.6 should revisit this too. If it is withdrawn, price paid falls
    back to the postcode's sales (`Property::Unknown`) with a one-line change.
  - In the code, `undercroft_sources::epc::Address` holds the address and postcode
    and nothing else does: it cannot be serialised or displayed, and its `Debug`
    hides it. The fixtures under `fixtures/epc/` keep the API's structure with fictional
    values (see `fixtures/README.md`).
- **For sources built on the client (3.3, 3.4):**
  - The client has no jurisdiction guard: a Scottish or Northern Irish postcode just
    returns 404 "no certificates". The source must declare England and Wales only,
    and must never turn an empty result into a `CLEAR` card.
  - `latest_per_uprn` collapses certificates by UPRN, so when an address-matched UPRN
    is shared by two flats it hides one of them. It breaks a tie on the same
    registration date by the higher certificate number.
  - A search can skip records it cannot read (`SearchResults::skipped`); say so rather
    than presenting the rest as everything.
  - The TTL equals the cache's 30-day ceiling, so there is no stale-if-error window:
    when the API is down, an expired entry is not served.
  - One `Epc` for the deployment (`Epc::new(&config)` hands out clones of one), because
    it holds the rate limit.
- **Use (3.3, 3.4):**
  - `EpcCertificates` (one source, England and Wales, UPRN required): `search_uprn`
    for the latest certificate, then its full record (`Epc::certificate`, cached 30
    days), and four cards, all `RUNNING_COSTS`, `UPRN_MATCH`, never `CLEAR` and
    never carrying the address. No certificates is `NO_PROPERTY_MATCH`, never `CLEAR`.
    An unknown UPRN returns 404 like a UPRN with no certificates. If the full
    record cannot be had (the request fails or times out, the register no longer has it
    (404), or it is for a different UPRN), all four cards stay: the band cards are built
    from the search summary, and `epc.solid-walls` and `epc.fabric` say they could not be
    checked and why (a caveat on every card), never `CLEAR`.
    - `epc.certificate`: `INFO` with the latest band and date; **`AMBER`** once the
      certificate is more than 10 years old (registration date plus 10 years).
    - `epc.rental-minimum`: the current band against EPC C from 1 Oct 2030, with the
      potential band, the transition rule (`counts_until`) and the policy text in
      `details.standard`. `A`–`C` `INFO` (a pass on today's band, not a guarantee);
      `D`, `E` `AMBER`; `F`, `G` `RED` (below today's E too); no recognised band
      `INFO` "could not tell". An expired certificate is at least `AMBER`.
    - `epc.solid-walls`: solid walls (`solid`, stone, `cob`) with no insulation:
      band E/F/G `RED`, D `AMBER`, C or better `INFO`, no recognised band `AMBER`.
      Fully insulated, or no solid walls: `INFO`. **Partly insulated, or unreadable**
      (no walls, Welsh or U-value text, a solid wall that does not say, contradictions,
      or the full record unavailable): "could not tell", `AMBER` at band E/F/G (an
      uninsulated solid wall cannot be ruled out) and `INFO` otherwise; never "no solid
      walls".
    - `epc.fabric`: `INFO` summary of roof insulation, glazing, main heating fuel and
      floor area, each "could not be read" or "not recorded" when it is.
    - Shown on every card, not only the first: several addresses under the UPRN,
      skipped records, an address-matched UPRN (from the full record's
      `uprn_source`), and an expired certificate.
    - Descriptions are the register's free text (`Solid brick, as built, no insulation
      (assumed)`, `Pitched, 100 mm loft insulation`, `Boiler and radiators, mains gas`).
      They are read by whole words and phrases (`epc/fabric.rs`); anything not
      recognised is unknown. Some certificates send them as
      `{ "value": ..., "language": "1" }`; these are handled.
    - The band is under `details.legacy_rating` and the rule under
      `details.standard.basis`, so the reformed metrics can be added beside them.
  - The address picker: `search_postcode`, `latest_per_address` (one entry per
    address, so flats sharing an address-matched UPRN both appear, and an address
    whose certificates differ in having a UPRN appears once, with the newest), and
    the full certificate for up to 30 unshared UPRNs to read `uprn_source`, through
    `Epc::picker_certificate`. That spends the picker's own share of the rate limit
    (`PICKER_BUDGET`, 2 a second, bursts of 10) and skips the read when the share is
    used up, so pickers cannot crowd out reports. All reads go through the cache with
    the 30-day TTL.
  - The picker returns only the address lines, UPRN, band and `uprn_confidence`.
  - **Full notice:** `epc::ADDRESS_NOTICE_FULL` is the notice from the licensing page,
    verbatim. The licence says those sharing the address data "must include a copy of
    this copyright and database right notice with the data", so the picker returns it
    whole (`address_notice`) next to the condensed attribution.
- **Coverage:** England and Wales. **Scotland has its own register, whose terms forbid
  automated scraping. Never scrape it.** NI has its own register too and is not
  supported.
- **Docs:** https://get-energy-performance-data.communities.gov.uk/api-technical-documentation

## Ofcom Connected Nations — broadband

- **Endpoint:** `GET https://api-proxy.ofcom.org.uk/broadband/coverage/{PostCode}`.
  - Header: `Ocp-Apim-Subscription-Key`.
  - This is the **only** broadband operation; there is no separate performance
    endpoint.
  - **Verified 2026-12-11 (live calls):** the postcode must be written **without its
    space** (`BA11LN`). With one (`BA1%201LN`) Ofcom answers 404 "Post code not
    found". Case does not matter. Undercroft sends the compact upper-case form.
- **Response (200):** one row per UPRN in the postcode.

  ```json
  { "PostCode": "BA11LN", "Count": 13, "Availability": [ {
      "UPRN": 10001138358, "AddressShortDescription": "FIRST FLOOR, …", "PostCode": "BA11LN",
      "MaxBbPredictedDown": 19, "MaxBbPredictedUp": 1,
      "MaxSfbbPredictedDown": -1, "MaxSfbbPredictedUp": -1,
      "MaxUfbbPredictedDown": 1800, "MaxUfbbPredictedUp": 220,
      "MaxPredictedDown": 1800, "MaxPredictedUp": 220 } ] }
  ```

  - `UPRN` is a JSON integer. Speeds are whole **Mbit/s**. **`-1` means "no such
    service predicted"**, not a speed. `Bb` is Basic, `Sfbb` Superfast and `Ufbb`
    Ultrafast; `MaxPredicted*` is the best of the three.
  - Seen in a dozen postcodes (England, Wales, Scotland and Northern Ireland, up to
    25 rows each): Basic always under 30, Superfast 30 to 299, Ultrafast 1,000 or
    more. A row can have Ultrafast and no Superfast, so a tier must not be read as
    implying the one below. Undercroft takes the best of all the speeds in a row.
  - Undercroft uses Ofcom's usual thresholds (Superfast 30, Ultrafast 300, gigabit
    1,000 Mbit/s). The terms do not state them and the API documentation is behind
    the portal's sign-in, so they are not verified against it, and no row between
    300 and 999 was seen to test the 300 boundary.
  - Each row has an address (`AddressShortDescription`) which Undercroft does not
    keep or show: only the UPRN and the speeds are cached.
- **No rows:** a postcode Ofcom has nothing for is
  `404 {"PostCode": "…", "Error": "Post code not found"}`. That includes postcodes
  that exist (LS1 1UR, IV2 7AA and HS1 2AB did) and Jersey. So a 404 is "no
  prediction", never "has broadband": Undercroft shows a rated `INFO` card ("Ofcom
  has no coverage predictions for this postcode (this is not the same as no
  broadband)"), rated rather than `UNAVAILABLE` so that Ofcom's attribution and
  disclaimer, which the engine adds only for rated cards, come with it. Any other
  404 (a moved route is `{"statusCode":404,"message":"Resource not found"}`) is an
  upstream error.
- **`Count` and large postcodes:** `Count` equalled the number of rows in every
  response seen (up to 25 rows). **Not verified for large postcodes**: whether
  Ofcom caps or pages a postcode with hundreds of UPRNs is unknown. A `Count`
  above the rows received is read as a truncated listing (the rows are
  summarised, the card is at best `INFO` and carries a caveat that not all
  premises were returned); a `Count` below the rows received, or counted rows with
  none sent, is an upstream error.
- **Number types:** every number seen is a JSON integer. Undercroft also reads a
  fractional or numeric-string speed (floored to whole Mbit/s, at least 1) and a
  numeric-string UPRN, so that no row is lost to its type; a field that is not a
  number skips the row, which is counted and keeps the card from being `CLEAR`.
- **Errors:** a wrong key is `401 {"statusCode":401,"message":"Access denied due to
  invalid subscription key. Make sure to provide a valid key for an active
  subscription."}`.
- **Headers:** no rate-limit headers are sent. A 200 carries `Cache-Control:
  public, max-age=1800` and `Last-Modified` (the time of the request, not of the
  data), so there is no data date for `data_as_of`.
- **The key:** the developer portal issues a primary and a secondary key, each 32
  hex characters, and `UNDERCROFT_OFCOM_KEY` must hold **one** of them. The two
  pasted together (64 characters) are refused by Ofcom with the 401 above.
- **Tiers** (both need Ofcom approval):

  | Tier | Rate | Quota |
  | --- | --- | --- |
  | Basic | 100 calls/min | 50,000 per rolling 28 days |
  | Premium | 500 calls/min | 150,000 per rolling 28 days |

  Undercroft paces itself at 90 a minute with bursts of 10, so that a rolling
  60 seconds never sees more than 100. The 28-day quota is not
  tracked; one call per postcode a week, from the cache, keeps well under it.
- **Terms** ("Ofcom API terms of use 2025", read 2026-12-11 from
  https://www.ofcom.org.uk/siteassets/ofcom/phones-telecoms-and-internet/advice-for-consumers-/broadband-and-mobile-coverage-checker/ofcom-api-terms-of-use-2025.pdf):
  - Free, and commercial use is allowed (clause 3.1).
  - 4.2.1: acknowledge Ofcom with the "powered by Ofcom API" logo
    (`https://www.ofcom.org.uk/siteassets/resources/images/illustrations/logos/powered-by-ofcom-api.png`).
  - 4.2.2: wherever the data is shown to third parties, show this text clearly
    near it (Undercroft puts it in `attributions[]`, word for word):
    > The data displayed on broadband coverage availability uses source data from
    > Ofcom. The predicted speeds provided in the API data are provided by the
    > leading UK ISPs. We understand that Ofcom did not receive data for every
    > premise in the UK and that Ofcom continue to work with industry to fill in
    > the gaps. If no predictions are shown for your address this does not
    > necessarily mean broadband is not available and we suggest that you check
    > availability on the ISP websites. For further information about the Ofcom
    > APIs read their FAQs.

    (The same clause has a longer mobile-coverage text, which does not apply.)
  - 4.3.2: do not modify, translate or delete any portion of the information.
    Undercroft summarises it in cards, and keeps Ofcom's descriptors as written.
  - 4.3.4: use the descriptors **Basic**, **Superfast** and **Ultrafast** as
    Ofcom writes them. Undercroft's cards and `details` use exactly those words.
  - 4.3.6: you must not cache, aggregate or store the information to build a
    partial or full dataset of your own, and **anything cached for performance
    must be held no longer than one month**. Rows are kept only in the cache, for
    7 days; the cache's own ceiling for this source is 30 days, which also bounds
    stale-if-error.
  - 4.3.3: the rate limit and quota above bind.
- **Mobile:** the legacy mobile API was decommissioned on **30 Nov 2026**, and
  `api-proxy.ofcom.org.uk/mobile/...` now returns 404. Its replacements, a 2G API and
  a 4G/5G "Mobile Checker UPRN Coverage" API, are on a new portal
  (https://apim-cnapi-shared-prod.developer.azure-api.net/). Not on the roadmap yet.
- **Alternative:** bulk Connected Nations CSVs at postcode or output-area level.

## HM Land Registry — Price Paid Data

- **SPARQL:** `https://landregistry.data.gov.uk/landregistry/query`, as
  `GET ?query=` (or `POST`) with `Accept: application/sparql-results+json`. It is
  live; the latest sale seen for BA1 1LN was 2026-08-26.
  - Checked 2026-12-08: a postcode answers in under a second. A syntax error is a
    `400` with a `text/plain` parse error. No server-side cap on rows was seen (a
    query with `LIMIT 20000` returned all 13,703 matching rows), so Undercroft
    sets its own limit and asks for one row more to know when it was reached.
  - Every transaction record has `recordStatus` `add` (31.8 million of them):
    the store holds the current state, with HMLR's later changes and deletions
    already applied, so there are no change or delete records to reconcile.
  - Queries that scan the whole store (e.g. every predicate in use) time out;
    keep queries anchored on a postcode.
- **Linked Data API:**
  `https://landregistry.data.gov.uk/data/ppi/transaction-record.json?propertyAddress.postcode=…`
- **Fields:** price, date, property type, new build, **duration (freehold or
  leasehold)**, PAON, SAON, street, locality, town, district, county, and category
  A/B. The PAON can hold a building name and a number together
  (`BRIDGE HOUSE, 2`), and the SAON a floor (`FIRST FLOOR FLAT`).
- **UPRN:** the SPARQL transaction records and addresses carry **no UPRN**
  (checked 2026-12-08 on every predicate of BA1 1LN's records, including a sale of
  2026-08-26). Since 28 Aug 2026, HMLR publishes a monthly "Transaction unique
  identifier and UPRN look-up table" as a separate CSV download, with its own
  licence conditions (UPRNs are OS data under OGL; the address data stays under
  the Price Paid terms). HMLR does not say it is retrospective, and a transaction
  gets a UPRN only where AddressBase links to it. So Undercroft (3.6) matches the
  chosen property on PAON/SAON against its EPC address; using the look-up table
  would need a bulk ingest.
- **Matching on the EPC address:** using the EPC register's address to match
  sales is outside the EPC licence's energy-efficiency purposes. The owner
  accepted that risk for this use on 2026-12-08 (see the EPC licence notes). The
  match is strict and falls back to the postcode's sales when it is not sure; see
  "Price paid matching" in `docs/ARCHITECTURE.md`.
- **Category B:** a portfolio or bulk transfer can record the whole portfolio's
  price against each property, so Undercroft never raises a quick-resale `AMBER`
  on a pair that includes a category B sale (it is `INFO`, with a caveat).
- **Freshness:** the SPARQL answer does not say which monthly release it is, so
  cards carry the postcode's latest recorded sale as `data_as_of`.
- **Coverage:** England and Wales. Published on the 20th working day of each month.
  Category A from January 1995, category B from October 2013. It leaves out
  Right to Buy sales at a discount, transfers not for value, and leases of 7
  years or less, among others.
- **Licence:** OGL. HMLR asks for this attribution, word for word: "Contains HM
  Land Registry data © Crown copyright and database right 2021. This data is
  licensed under the Open Government Licence v3.0." Address fields derive from
  Royal Mail PAF via OS AddressBase Premium. Royal Mail and OS permit their use
  "for personal and/or non-commercial use" and to display them "for the purpose
  of providing residential property price information services"; other uses
  need Royal Mail's permission (address.management@royalmail.com). Flag this
  before any commercial deployment.

## PlanIt (nearby planning applications)

Verified by hand on 2026-12-11. Read with the London Datahub by one source, which
produces the card `development.applications` (listed as `PLANIT` in `/v1/sources`).

- **Endpoint:** `GET https://www.planit.org.uk/api/applics/json`
  - Parameters: `lat`, `lng`, `krad` (km), `recent` (days back from an
    application's **start date**), `app_size` (`Large` = major, `Medium`, `Small`),
    `app_state` (`Permitted`, `Undecided`, `Rejected`, `Withdrawn`, `Referred`,
    `Unresolved`, `Other`), `pg_sz` (default 300, at most 5,000; also 1,000 kB per
    request), `page` / `index`, `sort`, `select`, `compress`, `pcode`.
  - The envelope is `{from, to, total, records, secs_taken}`. `total` is the whole
    match count, so a page can be checked for being cut off.
  - A `krad` search returns nearest first. `distance` (km) is only returned when
    named in `select` (undocumented, works), and we recompute it from `location_x`
    / `location_y` anyway. `select` also keeps applicant and agent fields out of
    what we read.
  - A dense area is large: 3,393 applications within about 500 m of central London
    with no `recent` filter. We ask for the nearest 100 within 500 m and the last
    three years. Only if that page ends before the 250 m major radius do we ask
    again, for `app_size=Large` within 250 m.
  - **The two reads are cached apart (24 h each).** PlanIt cannot be asked twice in
    a minute, so on a cold report in a dense area the second request is refused by
    our own pacing at once: the card is INFO with a caveat that major developments
    "have not been checked yet", and that report is not kept. The next report, a
    minute on, takes the nearest page from the cache and spends its one request on
    the majors, which is when an AMBER can appear.
- **Errors:** 403 for a bad User-Agent or a blocked IP, 400 with an `error` field
  for other bad requests (including queries that run past about 45 s), 429 with
  `Retry-After`.
- **Rate limit:** the FAQ gives **one request a minute** as safe, a cap of about
  300 a day, and asks bulk users to run between 18:00 and 06:00. It also asks for a
  fixed identifier **including an email address** in the User-Agent. We send the
  shared client's User-Agent, which has a GitHub URL and no email. The client takes
  one request a minute and a 300-a-day budget (given back evenly, and holding at
  most 20 at a time), allows one in flight, never retries, and goes quiet for the `Retry-After` (10 minutes without one)
  after a 429 and for an hour after a 403. A cold report can therefore come back
  `UNAVAILABLE` / `RATE_LIMITED` rather than wait; it is cached for 24 h.
- **Coverage:** data from about 2000. Roughly 64% of locations are exact, 27% are
  derived from the postcode and about 9% have none, and the last are never found
  by a spatial search. So the card always says coverage may be incomplete, even
  when nothing is found. Applicant names are not stored ("See source").
- **⚠ Terms:** no licence. The FAQ says the data may be used for anything with no
  attribution needed, but that it is "not wise" to base a commercial service on the
  API. The planning documents it links to are copyright and we never fetch them. It
  is a one-person, donation-funded service. **Ask the operator before using it in
  production.** Behind `UNDERCROFT_ENABLE_PLANIT`, off by default; when off, the
  source reports `NOT_CONFIGURED` rather than failing startup.

## Planning London Datahub

Verified by hand on 2026-12-11.

- **Endpoint:** `https://planningdata.london.gov.uk/api-guest/applications/_search`,
  an open Elasticsearch endpoint (about 1.31 M applications). We `POST` a JSON
  query; `GET` with `q=` also works. The root of the host is a stock nginx page and
  no documentation, licence or rate limit is published. Imperva sits in front.
  - The geo field is `centroid` and **its `lat` / `lon` are strings**. Use
    `geo_distance` as a filter and `_geo_distance` to sort. There is no `location`
    field, and `_mapping` is blocked.
  - `valid_date` and `decision_date` are real `date` fields that print as
    `dd/MM/yyyy`, so a `range` filter with `"format": "dd/MM/yyyy"` compares dates,
    not text. Checked on 2026-12-11 with four `size: 0` / `size: 12` queries around
    one point in central London (500 m): 4,075 applications with no filter; 3,699
    since 01/01/2000; 1,568 since 11/12/2023, with dates running on through 2024
    whatever their day; and a calendar-year-2025 range returned only 2025 dates
    (523). Text comparison would have mixed years.
  - Size: the only signal is `development_type`, a keyword (`Major dwellings`,
    `Major retail and service`, `Major all other major developments`, `Minor …`,
    `Other house holder developments`, or null). `prefix: Major` finds the majors,
    and it is case-sensitive. `application_type` is analysed text, not
    aggregatable.
  - `decision` and `status` are free text that varies by borough (`Approved`,
    `TRN`, `Application Under Consideration`, …). A negated approval ("Not
    approved", "Not permitted") is a refusal, never an approval. An unrecognised
    value is treated as unknown status, which stays eligible for AMBER. `lpa_name` is clean; `borough`
    is not.
  - `track_total_hits: true` gives an exact total, and `_source` filtering works.
  - Syncs daily from the London boroughs.
- **Limits:** none published. We use 2 req/s (burst 4).
- **Coverage:** the boroughs only. We ask the Datahub only about a property whose
  local authority district (from the geocoder) is one of the 33 London planning
  authorities (the 32 boroughs and the City of London). A box around Greater London
  is used only when the district is unknown, because it takes in Watford, Epsom,
  Dartford and Brentwood. With PlanIt off, a property outside London makes the card
  `UNAVAILABLE` / `NOT_CONFIGURED`, never `CLEAR`.
- **⚠ Terms:** the endpoint appears in the GLA's own technical PDF, but no licence is
  published. Behind `UNDERCROFT_ENABLE_LONDON_DATAHUB`, off by default.

## Deprivation (bulk)

- **England: English Indices of Deprivation 2025.**
  - Published 30 Oct 2025 and **corrected 17 Nov 2025**, so use the corrected files.
  - Covers 33,755 LSOAs on 2021 boundaries. File 7 has every rank and score.
  - https://www.gov.uk/government/statistics/english-indices-of-deprivation-2025
  - **Verified 2026-12-11:** File 7 is a **plain CSV, not zipped**, and its name has
    no "v2":
    https://assets.publishing.service.gov.uk/media/691ded56d140bbbaa59a2a7d/File_7_IoD2025_All_Ranks_Scores_Deciles_Population_Denominators.csv
    (9,897,666 bytes, MD5 `5d2f8d8e5c944a9be5a2ca691062fb8a`, last modified 19 Nov
    2025). UTF-8, no byte order mark, CRLF, 59 columns, 33,755 rows. Headers are
    long names such as "Index of Multiple Deprivation (IMD) Rank (where 1 is most
    deprived)". Every rank column holds each rank once.
- **Wales:** WIMD 2025, released 27 Nov 2025.
  - **Verified 2026-12-11:** published only as an **OpenDocument spreadsheet**:
    https://www.gov.wales/sites/default/files/statistics-and-research/2025-11/wimd-2025-index-and-domain-ranks-by-small-area.ods
    (242,742 bytes, MD5 `3c8deda9da30194d973abe048f4f82c8`). Sheet
    `WIMD_2025_ranks` has the overall and 8 domain ranks of 1,917 LSOAs; sheet
    `Deciles_quintiles_quartiles` has the overall decile. The overall rank holds
    each rank once, but **domain ranks have ties** (e.g. two LSOAs at 1,592). Its
    guidance sheet states OGL v3.0.
- **Scotland:** SIMD 2020v2 is current; SIMD 2026 was planned but had not been seen
  as of 2026-12-07.
- **Northern Ireland:** NIMDM 2017.
- **Never compare ranks across nations.**
- **Licence:** OGL.

## Coal Authority (Mining Remediation Authority) — coal mining reporting area

Verified in PR 4.2.

- **Layers (hosted ArcGIS Online feature services, the same organisation as the
  Authority's own data.gov.uk WMTS):**
  - `https://services-eu1.arcgis.com/Qn4lKcPDVHNivEyr/ArcGIS/rest/services/DevelopmentHighRiskArea/FeatureServer/0/query`
    (about 40,000 polygons)
  - `https://services-eu1.arcgis.com/Qn4lKcPDVHNivEyr/ArcGIS/rest/services/DevelopmentLowRiskArea/FeatureServer/0/query`
    (about 28,600 polygons)
  - The **coal mining reporting area** is the union of the two layers. The Authority
    labels the first "Development High Risk Area" and the second "Development Low
    Risk Area"; both are "subject to change".
- **Query:** `f=json`, `geometry=<lon>,<lat>`, `geometryType=esriGeometryPoint`,
  `inSR=4326`, `spatialRel=esriSpatialRelIntersects`, `outFields=FEATURE_TY`,
  `returnGeometry=false`. At postcode precision `distance=250` and
  `units=esriSRUnit_Meter` are added (see Result). `maxRecordCount` is 2,000. The layers' own
  `dataLastEditDate` moves when the Authority republishes (last seen April 2026).
- **ArcGIS pitfalls, all handled as failures and never as "not in the area":**
  - HTTP 200 with an `{"error": {...}}` body.
  - `exceededTransferLimit: true` (a truncated answer).
  - A body with no `features` array.
  - Only an HTTP 200 body with an empty `features` array means "not in this layer".
- **Result:** High Risk Area → AMBER; Low Risk Area only → INFO; neither layer
  → CLEAR with the open-data caveat. If one layer fails, a High Risk hit still
  stands, otherwise the card is UNAVAILABLE.
  - **At a UPRN** the point is the building, and the layers are asked which polygons
    contain it.
  - **At postcode precision** the point is only the postcode's centre and the High
    Risk polygons are small, so the layers are asked which polygons come **within
    250 m** of it (the same reach as radon's postcode margin). A hit is still AMBER /
    INFO, but the card says "lies within 250 m of this postcode's centre", has
    `match_type` `PROXIMITY_METRES` with `distance_metres` 250, and carries a caveat
    that the property may be inside or outside. CLEAR then says only that nothing lies
    within 250 m. Checked against the live service: `distance` with `units` is honoured
    with `inSR=4326`.
- **Setting:** `UNDERCROFT_COAL_URL` replaces the service base URL (everything up to
  `/rest/services`), for if the hosted service moves or the default is down.
- **Rate limit:** each layer has its own client at 5 req/s (burst 10), so a report
  can make 10 req/s in all. Answers are cached for 30 days.
- **Licence:** the Authority's gov.uk metadata for both datasets says they are
  "provided free of charge under the terms of the OGL", and data.gov.uk lists the
  High Risk Area as `uk-ogl`. ⚠ The data.gov.uk record for the **Low Risk Area**
  has its licence field as `notspecified` although its gov.uk metadata says OGL.
  We treat both as OGL v3 and attribute accordingly; confirm with the Authority
  before a commercial launch.
- **Attribution:** "Contains public sector information licensed under the Open
  Government Licence v3.0. Source: Coal Authority (Mining Remediation Authority)."
- **Not used:** the BGS-hosted copy of the reporting areas
  (`map.bgs.ac.uk/arcgis/.../coalauthority_coal_mining_reporting_areas`) was serving
  a "Site Maintenance" page when probed.
- **Scope:** Great Britain. Northern Ireland is `OUT_OF_JURISDICTION`.
- **Canary:** `cargo xtask smoke` asks about WN6 7TN (Wigan), which must stay in the
  High Risk Area.

## BGS/UKHSA radon — Indicative Atlas of Radon in Great Britain (bulk)

Verified in PR 4.2.

- **Licence:** the 1 km Indicative Atlas is "free for commercial, research and public
  use under the Open Government Licence" (BGS dataset page). The "premium access"
  tier on the same page is a different, higher-resolution product (the licensed
  Radon Potential dataset) and is **not** used.
- **Attribution (required):** "Contains British Geological Survey materials © UKRI
  2022. Radon Potential classification UK Health Security Agency © Crown copyright
  2022".
- **Release:** GB v3, 1 December 2022. Download (7 MB zip, `Radon_indicative_atlas_GB_v3_ESRI.zip`):
  `https://www.bgs.ac.uk/download/radon-potential-indicative-atlas-data-for-great-britain/?wpdmdl=11858`
- **Shape:** an ESRI shapefile of 242,326 exact 1 km squares aligned to the British
  National Grid. `CLASS_MAX` (1–6) is the highest class within the square: the
  share of homes at or above the 200 Bq/m³ Action Level is 1 = under 1%,
  2 = 1–<3%, 3 = 3–<5%, 4 = 5–<10%, 5 = 10–<30%, 6 = 30% or more.
- **Ingest:** `undercroft ingest radon` loads the squares into `radon_grid`
  (`easting_km`, `northing_km`, `class_max`, `tile`) through the 3.1 framework
  (dataset name `radon`; only the `.dbf` and `.shp` are read, the polygons are
  checked to be the squares their grid reference says). Releases other than the
  one in `KNOWN_RELEASES` are refused. Refresh yearly, or on a new BGS release.
- **Result:** class 5–6 (10%+) → AMBER; class 2–4 → INFO; class 1 → CLEAR only if
  every square within the margin of the point is present and class 1. The margin is
  100 m at a building and 250 m at postcode precision, so a point near a square's
  edge takes the highest class of the squares it touches. A missing own square is
  UNAVAILABLE (`NO_PROPERTY_MATCH`) unless a class 5–6 neighbour is within the
  margin, which rates AMBER with a note that the atlas has no square for the point;
  a missing neighbour keeps the card at INFO. A property with no British National Grid
  coordinates is `NO_PROPERTY_MATCH` too. Without a loaded dataset (or a database) it
  is UNAVAILABLE / `NOT_CONFIGURED`.
- **Freshness:** the card's `retrieved_at` is the time of the read, `cached` is true
  (it is our copy) and `data_as_of` is the release date (1 Dec 2022 for GB v3), so
  an old load does not stop a report being cached. The attribution is built from the
  ingest's list of known releases, the one place its year is kept.
- **Caveat:** the atlas is indicative at 1 km; a measurement is the only way to know
  a property's level.
- **Scope:** Great Britain. Northern Ireland has its own atlas, which is not
  ingested.

## Defra strategic noise maps, round 4 (road and rail)

Read by PR 4.5. Checked live on 2026-12-11. Licence: Open Government Licence v3.0.

- **Which service.** Defra publishes two families of round 4 datasets, and one is a
  trap. Use the "All Metrics" datasets, each with `Lden`, `Lday`, `Leve`, `Lnight` and
  `LAeq16hr` layers. Do **not** use `road-noise-england-round-4-all` (the "Octave Band
  Data" dataset), whose `…_Lden_…_All_1000Hz` layers are single octave bands, not
  the A-weighted Lden.

  | | Road | Rail |
  | --- | --- | --- |
  | Service | `https://environment.data.gov.uk/spatialdata/road-noise-all-metrics-england-round-4/{wms,wcs}` | `https://environment.data.gov.uk/spatialdata/noise-data/{wms,wcs}` (the dataset page's own link; there is no rail-named service) |
  | Dataset id | `562c9d56-7c2d-4d42-83bb-578d6e97a517` | `3fb3c2d7-292c-4e0a-bd5b-d8e4e1fe2947` |
  | WMS layer | `Road_Noise_Lden_England_Round_4_All` | `Rail_Noise_Lden_England_Round_4_All` |
  | WCS coverage id | `562c9d56-…__Road_Noise_Lden_England_Round_4_All` | `3fb3c2d7-…__Rail_Noise_Lden_England_Round_4_All` |

  `…_All` is every source of that mode and `…_Maj` the sources the regulations call
  "major". We use `_All`. The roadmap and an earlier version of this file said that
  strategic noise maps model only major roads, railways and agglomerations: that was
  true of rounds 1 to 3. **Round 4 models every public road and railway in England**
  (Defra, "Explaining the 2022 noise maps"), so `_All` has levels beside minor roads
  too. Aircraft, industry and other sources are separate datasets and are not read.
- **What it is.** A GeoServer raster: modelled **exact levels in dB** (Float32, two
  decimals, e.g. `60.18`), not class bands. Cells are 10 m, on British National Grid
  (EPSG:27700), with edges on multiples of 5 m (cell (0, 0) is centred on
  E 82650, N 657600). The model gives levels at 4 m above ground, annual average,
  from a lower cutoff of 40 dB for Lden. The legend's classes (`<40`, `40 to <45`, …,
  `>=80`) are only styling. So the roadmap's "rate by a band's lower bound" rule is
  not needed: the card rates the exact value, rounded to 0.1 dB
  before it is compared, so a raw 64.95 reads 65.0 and is AMBER.
- **Three kinds of cell.**
  - A level: `40.0` upwards (we saw up to 81.4 for roads and 79.5 for rail).
  - **`0`**: no level modelled here. Below the cutoff or no source in range. Peak
    District moorland is `0` (66,803 of 90,000 cells in a 3 km window). It is never
    0 dB and never proof of quiet.
  - **`-96`**: the declared nil value (`swe:nilValue`): outside the mapped area.
    Cardiff and the sea are `-96`, so Wales is inside the raster's extent but empty.
    (A 1 km window of rail cells at Paddington held levels and `0`s but no `-96`.)
  - A window wholly outside the raster's extent (E 82645–655995, N 5335–657605)
    answers with HTTP **404** and an `ows:ExceptionReport` with
    `exceptionCode="InvalidSubsetting"` ("Empty intersection after subsetting").
- **Request (WCS 2.0.1 `GetCoverage`, used by 4.5).**
  `?service=WCS&version=2.0.1&request=GetCoverage&coverageId=<id>&subset=E(e0,e1)&subset=N(n0,n1)&format=application/gml+xml`.
  `subset` is in British National Grid metres, **easting first**. The answer is a
  GML `RectifiedGridCoverage` of the cells whose **centres** lie inside the window
  (so the client widens it by half a cell), with the cells as a `<tupleList>`, row by
  row from the north-west, and the grid in `gml:limits`, `gml:origin` and two
  `gml:offsetVector`s. The other formats are `text/plain` (a GeoTools dump: do not
  parse it), GeoTIFF and PNG/JPEG. We use a window of 10 m reach (building precision)
  or 50 m (postcode centre) around the point, so one small request per mode
  (a few KB).
- **Why not `GetFeatureInfo`.** It works (`info_format=application/json` answers
  `{"features":[{"properties":{"GRAY_INDEX":60.18…}}]}`, with `crs=EPSG:27700` and the
  bbox in easting-northing order) but it reads one pixel, which is the same cell the
  WCS gives (60.18 at E 525800, N 181900 by both). It says "no value" three ways: `GRAY_INDEX` `0`,
  `GRAY_INDEX` `-96`, or an empty `features` array outside the extent. Its errors,
  like WMS's generally, are an XML `ServiceExceptionReport` served **with HTTP 200**
  (an unknown layer, or an `info_format` that is not offered). That is the case
  4.5 guards against: only a 200 that parses as a coverage is read.
- **Rate limit: 429 after about three requests a second.** The service answers
  **HTTP 429**, `content-type: text/html`, no `Retry-After`, with a page saying "You
  are making too many requests" (and a link to
  `https://environment.data.gov.uk/support` for large amounts of data). Found when a
  script made roughly 40 requests in a few seconds, again recording fixtures at
  about 3 a second, and cleared within a minute. 4.5 limits each mode to 1 request a
  second (burst 2). Road and rail share a host, so together they stay within 2 a
  second, below the threshold; a cold report makes two requests. A throttling page can in principle
  come with a 200, so a 200 that is not a grid is an error, never "no noise".
- **Cache.** A fixed publication: dataset creation and revision date 2023-12-08,
  update frequency "notPlanned" (the next round is five years on). 4.5 caches each read
  for 90 days (per mode, per point and reach). A card carries both dates:
  `retrieved_at` is when the service was asked (the first read, for a cached one) and
  `data_as_of` is the publication date, 2023-12-08, which is what the data describes.
- **A grid must cover the window asked for.** A WCS answer is a grid of whatever cells
  fall in the subset, so 4.5 checks that the grid's index range spans every cell
  centre inside the requested window and treats a shorter one as a decode error
  (`UNAVAILABLE`), never as no noise: a loud cell beyond a clipped edge was not read.
  Likewise only a 404 that says "Empty intersection" is read as outside the raster;
  any other subsetting error is an error and is not cached.
- **Attribution (required, as the datasets' pages give it):** "© Department for
  Environment, Food & Rural Affairs copyright and/or database right 2023. All rights
  reserved." Licence: Open Government Licence.
- **Severity.** Lden at or above 65 dB is AMBER and at or above 75 dB is RED, for road
  and rail alike: one card, `environment.noise`, rated by the louder mode. Cells within
  10 m of the point (building precision) or 50 m (postcode centre) are read, and
  the card is rated by the loudest. At postcode precision the card says so, gives
  the distance to that cell, and carries a postcode-level caveat. The reach is a choice:
  a UPRN's point is a few metres off the facade, and a postcode centre is the middle of
  a few tens of metres of buildings but can be well off a rural property.
- **No false reassurance.** "No level modelled" is `CLEAR` only with a caveat that the
  maps are modelled, stop at 40 dB, cover road and rail only, and are not proof of
  quiet. A mode that cannot be read, or whose point is outside the mapped area, never
  leaves a `CLEAR`: the card is `UNAVAILABLE` unless the other mode already makes it
  AMBER or RED, and then it says what could not be read, and the report is not cached.
- **Caveats on every card.** Modelled, not measured; annual averages; road and rail only
  (no aircraft, industry, building sites or neighbours); 10 m grid at 4 m above
  ground; what a home hears depends on its distance from the source, screening and
  glazing.
- **Scope.** England only (the raster is nil in Wales; Edinburgh is outside its extent).
  Scotland and Wales publish their own noise maps, which are not read, so those reports
  show `OUT_OF_JURISDICTION`.

## Later-phase hazards (verify licence in the PR that adds them)

- **Defra Round 4 strategic noise maps:** done in 4.5, see
  [its section](#defra-strategic-noise-maps-round-4-road-and-rail).
- **EA:** historic landfill, reservoir flood extents and NCERM: done in 4.4, see
  [its section](#environment-agency--historic-landfill-reservoir-flood-extents-and-ncerm).
  (Landfill is not OGL.)
- **Wales (NRW / DataMapWales) and Scotland (SEPA):** done in 4.6, see
  [their section](#natural-resources-wales-and-sepa--devolved-flood-maps).
- **Northern Ireland (DfI Flood Maps NI):** **not** open for reuse; licensed through
  Land & Property Services at cost. Stays `OUT_OF_JURISDICTION`.

## Not available as open data

These are deliberately out of scope:

- **Council tax band:** VOA has no public API.
- **Cladding and building safety:** no open data at property level.
- **Contaminated land:** council registers only, with no national dataset.
- **Lease length and ground rent:** not in Price Paid Data.
- **Subsidence:** BGS GeoSure at property level is paid; only a 5 km hex version is
  open.
- **Japanese knotweed:** no authoritative open data.
