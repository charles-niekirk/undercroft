# Data licences

Every dataset Undercroft serves: its licence, the attribution text the code emits,
how long it is kept, what it restricts, and whether it is cleared for launch.

This file is a record, not legal advice. Where the repo does not settle a question it
says **unconfirmed** and cites what was found. It does not resolve any owner decision.

**How it was built.** The source list comes from the source registry
(`crates/undercroft-sources/src/registry.rs`, as of `a6f0ce6`), the postcodes.io
geocoder that runs before the fan-out, and the bulk datasets in
`crates/undercroft-ingest/src/dataset.rs`. Attribution strings are quoted from the
code. TTLs come from each source's `ttl()` or `TTL` constant and the cache's
retention ceilings (`crates/undercroft-cache/src/policy.rs`). Licence facts come from
[SOURCES.md](SOURCES.md), which records where each was read and when. If this file and
the code disagree, the code is what ships: fix this file.

**Status** is one of:

- **OK**: SOURCES.md records a licence that allows what Undercroft does, and nothing
  open is recorded against it.
- **Owner check needed**: something about the licence or its terms is open. The item
  is listed under "Before launch: owner decisions" below, or flagged in SOURCES.md.

---

## Before launch: owner decisions

None of these is resolved. The maintainer has to settle each before Undercroft is
offered to anyone else. "Resolved" means the maintainer says so in the PR or commit
that closes it, and this section is updated then.

### 1. EPC addresses are used to match price paid sales (3.6)

- **What:** at building precision, the price paid source reads the address on the
  property's EPC certificate and compares it to each sale's address, so the card can
  show that property's sales. The address is only compared. It is not shown, logged or
  kept under price paid, and it is read through EPC's own cache entry, so EPC's
  retention applies (30 days).
- **Why it is open:** the EPC register licenses address and postcode fields for
  energy-efficiency-related purposes only (see [EPC](#epc-energy-performance-certificates)).
  Matching sales is outside the purposes SOURCES.md lists. SOURCES.md and
  ARCHITECTURE.md record that the owner accepted the risk on 2026-12-08 and that 5.6
  should revisit it.
- **If it is withdrawn:** price paid falls back to the postcode's sales with
  `Property::Unknown`, "with a one-line change" (SOURCES.md, EPC section).

### 2. EA historic landfill: the licence has a one-year term (4.4)

- **What:** the historic landfill dataset is under the
  [Environment Agency Conditional Licence](https://www.gov.uk/government/publications/environment-agency-conditional-licence/environment-agency-conditional-licence),
  not the OGL. The dataset's abstract says the licence "has a limited duration of one
  year at the end of which it will terminate automatically without notice". Nothing in
  the repo says when that year started.
- **To do:** confirm or renew the licence with the Environment Agency.
- **Personal data:** the dataset holds personal data (individuals, or sites run by an
  individual or partnership). The code never requests or returns the licence holder or
  operator fields (`lic_hold`, `licholdadd`, `siteopname`, `siteopadd`). The
  `site_name` and `site_add` it does return can still identify a site run by an
  individual, such as a named farm or yard, so they may be personal data too.
- **Where it appears:** the `environment.landfill` card, from the `EA_ENVIRONMENT`
  source. Reservoir flood extents and coastal erosion, read by the same source, are
  OGL.

### 3. Coal Authority Low Risk Area: licence field says `notspecified` (4.2)

- **What:** the Authority's gov.uk metadata for both coal datasets says they are
  "provided free of charge under the terms of the OGL", and data.gov.uk lists the High
  Risk Area as `uk-ogl`. data.gov.uk lists the **Low Risk Area**'s licence as
  `notspecified`.
- **Today:** the code treats both as OGL v3.0 and attributes accordingly.
- **To do:** confirm with the Authority (now the Mining Remediation Authority) before a
  commercial launch.

### 4. SEPA flood maps: the service says OGL, the viewer's terms say personal use (4.6)

- **What:** the `Open/Flood_Maps` service states "©SEPA 2025; this SEPA product is
  licensed under the Open Government Licence version 3.0". The terms for SEPA's flood
  map *viewer* (https://www.sepa.org.uk/flood-map-help-pages/terms-conditions/) say the
  maps are for personal use only and cannot be used for "any commercial, business,
  professional or other income generating purpose", or for derived products. SOURCES.md
  records that the two do not agree about who may reuse the data.
- **Also:** the service points to an attribution statements PDF that answers 404, so
  any longer per-dataset statement is not shown.
- **To do:** confirm with SEPA that the service's OGL applies to what Undercroft
  serves.

### 5. PlanIt and the London Planning Datahub publish no licence terms (4.1)

- **What:** neither publishes a licence for its data. The code labels both
  `No published licence` (`planning_applications::classify::LICENCE`). Both are off by
  default and each sits behind its own flag, `UNDERCROFT_ENABLE_PLANIT` and
  `UNDERCROFT_ENABLE_LONDON_DATAHUB`. While both are off the source reports
  `UNAVAILABLE` / `NOT_CONFIGURED`.
- **PlanIt:** its FAQ says the data may be used "for anything you want", with no
  attribution needed, but that it is "not wise" to base a commercial service on the
  API. It is a one-person, donation-funded service. The planning documents it links to
  are copyright, and Undercroft never fetches them. SOURCES.md says to ask the
  operator before using it in production.
- **London Planning Datahub:** the endpoint appears in the GLA's own technical PDF, but
  no licence, documentation or rate limit is published for it (SOURCES.md).
- **To do:** decide whether either is switched on in production, and get terms from
  the operators first.

### 6. PlanIt asks for a contact email in the User-Agent (4.1)

- **What:** PlanIt's FAQ asks for a fixed identifier **including an email address** in
  the User-Agent. Undercroft sends the shared client's User-Agent for every upstream,
  `undercroft/<version> (+https://github.com/charles-niekirk/undercroft)`, which has
  a GitHub URL and no email.
- **To do:** decide which contact address to publish, and whether to send it to
  PlanIt. If it is enabled, the change belongs in the upstream client, not in this
  PR. Until then PlanIt stays off.

### 7. Does a saved report count as storage under Ofcom's clause 4.3.6? (5.3)

- **What:** clause 4.3.6 is written for data "cached for performance", held "no longer
  than one month", and forbids storing the information to build a dataset of your own.
  A saved report (`POST /v1/reports`) is a copy a user chose to keep, not a cache entry.
  Whether the clause covers it, allows it, or whether keeping Ofcom data in a user's
  snapshot needs Ofcom's agreement, is not recorded anywhere this repo cites.
- **What the code does meanwhile:** a snapshot holding an Ofcom card is held no longer
  than the cache would hold that data: 14 days from when it was fetched (TTL + stale
  window, see [Saved reports](#saved-reports)), well inside "one month".
- **To do:** decide whether snapshots may hold Ofcom cards at all, and if so for how
  long. If not, the save handler can leave the card out (with a note) or refuse.

### 8. Saved reports holding PlanIt or Datahub cards (5.3)

- **What:** PlanIt and the London Planning Datahub publish no licence (decision 5). The
  cache keeps their data 8 days (24-hour TTL + 7-day stale window), but there is no
  retention ceiling for `PLANIT`, so a snapshot holding a `development.applications`
  card is kept the default 30 days from saving: almost four times as long as the cache.
- **To do:** decide, with decision 5, whether a snapshot may hold their data for 30
  days, or should be held to the cache's 8 (by giving `PLANIT` a ceiling in
  `DEFAULT_MAX_TTLS`, which also caps the cache). Both are off by default, so this only
  matters once either is switched on.

### Also flagged in SOURCES.md for 5.6, not in the list above

These are recorded as open in SOURCES.md but are not among the numbered items the
roadmap asks 5.6 to carry. They are here so they are not lost.

- **The address picker's use of EPC addresses (3.3).** The maintainer decided the picker
  is an energy-efficiency-related purpose: the addresses are offered to choose the
  property whose energy performance the report shows, alongside each address's band.
  SOURCES.md says "PR 5.6 should revisit this". If it does not hold, the picker can
  list ONSUD's UPRNs alone. Whether the picker's purpose fits the licence is
  unconfirmed.
- **Royal Mail's terms for Price Paid addresses (3.6).** The sale addresses on price paid
  cards come from Price Paid Data, whose address fields derive from Royal Mail PAF
  through OS AddressBase Premium. See [Price Paid Data](#hm-land-registry-price-paid-data)
  for the terms. SOURCES.md says "Flag this before any commercial deployment".

---

## Summary

"Retention" is the longest a cached entry can sit in the cache (memory, and the
`cache_entries` table when there is a database). The rules, from the code:

- An entry is fresh for its **TTL**. After that it may be served stale, only if the
  upstream fetch fails, for the **stale window**: 7 days by default
  (`DEFAULT_STALE_WINDOW`), so retention is TTL + 7 days.
- A **ceiling** (`DEFAULT_MAX_TTLS`) bounds the TTL and the stale window together. Only
  Ofcom and EPC have one, each 30 days, so their retention can never exceed 30 days.
  EPC's TTL is 30 days, so its ceiling is what ends its entries. Ofcom's TTL is fixed at
  7 days (`Broadband::new` sets it, and no production code sets another), so its entries
  end at TTL + 7 days = 14 days and the ceiling never comes into play.
- Expired rows are deleted from Postgres by a purge job that runs hourly
  (`PURGE_EVERY` in `apps/undercroft/src/server.rs`), so a row can outlive its
  retention by up to an hour.
- An assembled report is also kept in memory, for the shortest TTL of the cards in it
  and at most 1 hour (`DEFAULT_MAX_REPORT_TTL`).
- Bulk datasets are not cached. They sit in PostGIS until the next `undercroft ingest`
  swaps in a newer release.
- A **saved report** (`POST /v1/reports`, 5.3) is a copy of every card in it, kept in the
  `saved_reports` table. See [Saved reports](#saved-reports).

| Source id | Dataset | Licence | TTL | Retention | Status |
| --- | --- | --- | --- | --- | --- |
| `POSTCODES_IO` | postcodes.io (ONS Postcode Directory) | OGL v3.0, with OS and Royal Mail data | 30 days | 37 days | OK |
| `PLANNING_DATA` | planning.data.gov.uk | OGL v3.0, some datasets contain OS data | 7 days | 14 days | OK |
| `EA_FLOOD_WARNINGS` | EA real-time flood monitoring | OGL v3.0 | 15 minutes (areas and boundaries 7 days) | 7 days 15 minutes (areas 14 days) | OK |
| `EA_FLOOD_RISK` | EA Flood Map for Planning, NaFRA2 | OGL v3.0 | 30 days | 37 days | OK |
| `EA_ENVIRONMENT` | EA landfill, reservoir extents, NCERM | Landfill: EA Conditional Licence. Others: OGL v3.0 | 30 days | 37 days | **Owner check needed** (landfill, decision 2) |
| `NRW_FLOOD` | NRW Flood Risk Assessment Wales | OGL v3.0 | 30 days | 37 days | OK |
| `SEPA_FLOOD` | SEPA flood maps | OGL v3.0 per the service, personal use per the viewer's terms | 30 days | 37 days | **Owner check needed** (decision 4) |
| `POLICE_UK` | data.police.uk API and bulk archive | OGL v3.0 | 30 days per cell and month (24 hours for the newest month and the month list) | 37 days; archive until next load | OK |
| `EPC` | EPC register (Get energy performance of buildings data) | OGL v3.0, except address and postcode fields | 30 days | 30 days (ceiling) | **Owner check needed** (decision 1) |
| `HMLR_PRICE_PAID` | HM Land Registry Price Paid Data | OGL v3.0, address fields under Royal Mail and OS terms | 7 days | 14 days | **Owner check needed** (decision 1, and Royal Mail terms) |
| `OFCOM_BROADBAND` | Ofcom Connected Nations coverage API | Ofcom API terms of use 2025 | 7 days | 14 days (the 30-day ceiling is a cap, and is never reached); a saved report holding it, 14 days from fetch | **Owner check needed** (saved reports, decision 7) |
| `COAL_AUTHORITY` | Coal mining reporting area | OGL v3.0 (Low Risk Area's data.gov.uk licence field is `notspecified`) | 30 days | 37 days | **Owner check needed** (decision 3) |
| `RADON` | BGS/UKHSA Indicative Atlas of Radon, 1 km (bulk) | OGL v3.0 | 30 days for the source's report entries (`ttl()`) | Dataset until the next load | OK |
| `DEFRA_NOISE` | Defra strategic noise maps, round 4 | OGL v3.0 | 90 days | 97 days | OK |
| `PLANIT` | PlanIt, and the London Planning Datahub | No published licence | 24 hours | 8 days; a saved report holding it, 30 days from saving | **Owner check needed** (decisions 5, 6 and 8; off by default) |
| `DEPRIVATION` | English Indices of Deprivation 2025, WIMD 2025 (bulk) | OGL v3.0 | 30 days for the source's report entries (`ttl()`) | Dataset until the next load | OK |
| `OS_OPEN_UPRN` | OS Open UPRN (bulk) | OS OpenData, under OGL v3.0 | Bulk | Until the next load | OK |
| `ONSUD` | ONS UPRN Directory (ONSUD, bulk) | OGL v3.0, under ONS terms for UPRN products | Bulk | Until the next load | OK |

`PLANIT` is the source id for the one `PlanningApplications` source, which reads PlanIt
and the London Planning Datahub (its card is `development.applications`). Cards that
used the Datahub name `LONDON_PLANNING_DATAHUB` in their provenance. `DEPRIVATION` and
`RADON` read bulk tables: the bulk datasets stay until the next load, and the 30-day TTL
is for the source's own cache entries. `OS_OPEN_UPRN` and `ONSUD` are bulk datasets with
their own source ids, read by the `?uprn=` lookup and the address picker, and are not
registered sources. `POLICE_UK` also reads the bulk archive for neighbourhood baselines.

The default licence is the
[Open Government Licence v3.0](https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/)
(OGL). The code's short name for it is `OGL-UK-3.0` (`undercroft_core::OGL_V3`), which is
what `provenance.licence` and `GET /v1/sources` show.

### Saved reports

A saved report holds each card's data as it was when saved, so each source's retention
limit applies to it as it does to the cache. The rule (`saved::expires_at` in
`crates/undercroft-api/src/saved.rs`):

- **The whole snapshot is capped.** It expires at the earliest of 30 days after it was
  saved (`SAVED_REPORT_TTL`) and, for each card from a source with a retention ceiling,
  as long after the card's data was fetched as the cache would keep it (from its
  `retrieved_at`; for an `UNAVAILABLE` card, which holds no data, the save time). No card
  is stripped or expired on its own: the snapshot is served whole until its expiry and
  not at all after it.
- **The limits are the cache's own retention**, computed in one place
  (`Policy::retention`: the TTL plus the stale window, within the ceiling in
  `DEFAULT_MAX_TTLS`) and read through `Engine::retention_limit`. A snapshot never keeps
  a source's data longer than the cache does:
  - Ofcom: **14 days** from when the coverage was fetched (its 7-day TTL and the 7-day
    stale window; the 30-day ceiling is never reached). This is the cache's real
    retention, not the 30-day ceiling, so a snapshot holds Ofcom data no longer than
    the cache. Whether clause 4.3.6 allows a snapshot at all is decision 7.
  - EPC: **30 days** from when the certificate was fetched, equal to `epc::TTL` and the
    ceiling, since EPC data is personal data whose retention is its TTL. A test
    (`the_epc_limit_is_its_ttl_and_ofcoms_is_what_the_cache_keeps`) keeps both.
  - Other sources have no ceiling, so 30 days from saving applies. For PlanIt and the
    Datahub that is longer than the cache's 8 days: decision 8.
- **Too short to keep.** A report whose snapshot would expire in under an hour
  (`MIN_SAVED_LIFETIME`), because a cached card's data is nearly at its limit, is not
  saved: the API answers `503 report-expiring` with `Retry-After` for when that data
  will be fetched afresh.
- **Price paid cards** count under `HMLR_PRICE_PAID`, not EPC: the EPC address is only
  compared and is in no card (decision 1). Royal Mail's terms for price paid addresses
  set no time limit that this repo records, so those cards fall under the 30 days from
  saving.
- **Deleted, not hidden.** Past `expires_at` a snapshot is never served, and the purge job
  in `serve` deletes its row within the hour (`PURGE_EVERY`). A test checks that the rows
  are gone from the table.
- **Who saved it** is recorded: `saved_by` is the API key's row id in `api_keys` (`NULL`
  when keys are not required), set to `NULL` if that key row is ever deleted. It is
  never returned by the API. There is no per-key cap on saved reports yet; 5.5 adds one.
- **Not cached downstream.** Saved reports are sent `Cache-Control: private, no-store`.

---

## How attributions reach a response

- Each source declares its attributions (`Source::attributions`). The report's
  `attributions[]` holds those of the sources that produced a **rated** card (anything
  but `UNAVAILABLE`), without repeats, plus the geocoder's.
- When a report used OS Open UPRN or ONSUD (a `?uprn=` at building precision), the
  attributions those loads recorded are added too, with the release's year.
- `GET /v1/sources` lists every source's attributions whether or not a report used it.
- `GET /v1/postcodes/{postcode}/addresses` returns the attributions for what it lists.
  When it lists an EPC address it also returns the register's full notice as
  `address_notice`, because the licence asks for a copy to go with shared address data.
- The quoted strings below are the text in code. Strings with a year are filled at
  run time as stated.

---

## Sources

### postcodes.io

- **Source id:** `POSTCODES_IO`, the geocoder that runs before the fan-out.
- **Licence:** OGL v3.0. The data is the ONS Postcode Directory, which contains OS and
  Royal Mail data (SOURCES.md).
- **Attribution** (`postcodes/context.rs`, `YYYY` is the year of the lookup; added to
  every report): "Contains OS data © Crown copyright and database right YYYY. Contains
  Royal Mail data © Royal Mail copyright and database right YYYY. Source: Office for
  National Statistics licensed under the Open Government Licence v3.0."
- **TTL and retention:** 30 days, 37 with the stale window.
- **Restrictions:** none recorded beyond the attribution. The terms of use of the
  public `api.postcodes.io` service itself are not recorded in SOURCES.md, which says
  only that it publishes no rate limit and can be self-hosted: unconfirmed.
  `UNDERCROFT_POSTCODES_URL` points at a self-hosted copy.
- **Privacy:** every report and every address listing sends the postcode to
  postcodes.io, a third party, unless self-hosted.
- **Status:** OK.

### planning.data.gov.uk

- **Source id:** `PLANNING_DATA`. England only.
- **Licence:** OGL v3.0. Some datasets contain OS data, so OS is attributed.
- **Attribution** (`planning/mod.rs`, `YEAR` is the current year; each dataset's own
  `attribution-text` from `/dataset.json`). Four entries:
  1. "Contains public sector information from planning.data.gov.uk licensed under the Open Government Licence v3.0."
  2. "© Historic England YEAR. Contains Ordnance Survey data © Crown copyright and database right YEAR. The most publicly available up to date Historic England GIS Data can be obtained from https://historicengland.org.uk."
  3. "© Natural England copyright. Contains Ordnance Survey data © Crown copyright and database right YEAR."
  4. "Contains Ordnance Survey data © Crown copyright and database right YEAR." (linked to http://os.uk/opendata/licence)
- **TTL and retention:** 7 days, 14 with the stale window.
- **Restrictions:** Historic England's statement asks for the date the data was
  obtained. Each card's `provenance.retrieved_at` gives it.
- **Status:** OK.

### Environment Agency: real-time flood monitoring (live warnings)

- **Source id:** `EA_FLOOD_WARNINGS`. England only.
- **Licence:** OGL v3.0, with the EA's attribution sentence required.
- **Attribution** (`flood_live/mod.rs`, the EA's own wording, without a final full stop):
  "This uses Environment Agency flood and river level data from the real-time data API (Beta)"
- **TTL and retention:** the warnings list 15 minutes. The area list and each boundary
  7 days. The source will not show a warnings list older than 1 hour
  (`WARNINGS_MAX_AGE`), though the cache keeps it for the stale window.
- **Restrictions:** the service is a beta with no SLA and "not for safety-critical
  use" (SOURCES.md). It does not replace the EA's own warnings.
- **Status:** OK.

### Environment Agency: Flood Map for Planning and NaFRA2

- **Source id:** `EA_FLOOD_RISK`. England only.
- **Licence:** OGL v3.0. Address-linked layers carry OS terms, and Undercroft uses only
  the polygon layers (SOURCES.md).
- **Attribution** (`flood_risk/mod.rs`): "© Environment Agency copyright and/or database
  right 2025. All rights reserved."
- **TTL and retention:** 30 days, 37 with the stale window.
- **Restrictions:** the datasets say they are "not suitable for identifying whether an
  individual property will flood". Every card carries that caveat.
- **Status:** OK.

### Environment Agency: historic landfill, reservoir flood extents, coastal erosion

- **Source id:** `EA_ENVIRONMENT`. England only. Cards `environment.landfill`,
  `environment.reservoir-flood` and `environment.coastal-erosion`.
- **Licence:**
  - Reservoir extents and National Coastal Erosion Risk Mapping: OGL v3.0.
  - Historic landfill: **not OGL**. The
    [Environment Agency Conditional Licence](https://www.gov.uk/government/publications/environment-agency-conditional-licence/environment-agency-conditional-licence),
    which SOURCES.md describes as OGL-like (commercial use allowed, attribution
    required) with two added conditions: a one-year term that ends it automatically, and
    a personal-data warning. The card's `provenance.licence` is
    `Environment Agency Conditional Licence`.
- **Attribution** (`ea_environment/mod.rs`, two entries):
  - "© Environment Agency copyright and/or database right 2025. All rights reserved."
  - Landfill, "© Environment Agency copyright and/or database right 2024. All rights
    reserved. Contains information © Local Authorities"
- **TTL and retention:** 30 days, 37 with the stale window.
- **Restrictions:**
  - Never returns or caches the landfill licence holder or operator fields, or the
    reservoir undertaker (small reservoirs can be owned by individuals).
  - The EA is not the regulator for historic landfills, and the data may be incomplete.
    A `CLEAR` landfill card says only that historic landfill records were checked.
- **Status:** **Owner check needed**: decision 2. The reservoir and erosion parts have
  nothing open against them.

### Natural Resources Wales: Flood Risk Assessment Wales

- **Source id:** `NRW_FLOOD`. Wales only.
- **Licence:** OGL v3.0 (the layer group's metadata page).
- **Attribution** (`nrw_flood/mod.rs`, one string, NRW's statement with the year after
  the HydroSolutions copyright line left out so it does not go stale): "Contains Natural
  Resources Wales information © Natural Resources Body for Wales and database right. All
  rights reserved. Flood flow estimates are based upon FEH methodology and data, © and
  database right UKCEH 2015*, using WinFap FEH and/or the Revitalised Flood Hydrograph
  Modelling Tool © Wallingford HydroSolutions Limited or its licensors. Catchment
  descriptors or other extracts from the FEH Web-Service, if supplied, are © and database
  right UKCEH 2015*. All rights reserved. *UKCEH 2015. The Flood Estimation Handbook (FEH)
  Online Service, UK Centre for Ecology & Hydrology, Wallingford, Oxon, UK. Contains
  Ordnance Survey Data. Ordnance Survey Licence number AC0000849444. Crown Copyright and
  Database Right."
- **TTL and retention:** 30 days, 37 with the stale window.
- **Restrictions:** NRW's mapping "is not specific to individual properties" and has no
  official status for planning. Every card says so.
- **Status:** OK.

### SEPA flood maps

- **Source id:** `SEPA_FLOOD`. Scotland only.
- **Licence:** the service says OGL v3.0. The viewer's terms say otherwise. See
  decision 4.
- **Attribution** (`sepa_flood/mod.rs`, the service's own statement): "©SEPA 2025; this
  SEPA product is licensed under the Open Government Licence version 3.0"
- **TTL and retention:** 30 days, 37 with the stale window.
- **Restrictions:** SEPA's terms call the maps "indicative and of a strategic nature" and
  say it is inappropriate to use them to assess flood risk to an individual property.
  Every card says so.
- **Status:** **Owner check needed**: decision 4.

### data.police.uk

- **Source id:** `POLICE_UK`. England, Wales and Northern Ireland. Police Scotland
  publishes nothing, so Scotland is `OUT_OF_JURISDICTION`.
- **Licence:** OGL v3.0.
- **Attribution** (`crime/mod.rs`; the archive's own record in `police.rs` is the same
  words): "Contains public sector information from data.police.uk licensed under the
  Open Government Licence v3.0."
- **TTL and retention:** API: 30 days for a 250 m cell and month, 24 hours for the newest
  month and for the month list, plus the 7-day stale window. Archive: the latest 24
  months of street files, in PostGIS until the next `undercroft ingest police-archive`.
  The archive table holds month, force, category, last outcome, LSOA, district and a
  point. It does not hold crime ids, location text or the free-text context column.
- **Restrictions:** the OGL attribution only. SOURCES.md says none is stated beyond the
  OGL. Some forces publish nothing or leave months thin (SOURCES.md lists them). That
  is a coverage matter, handled by the cards, not a licence one.
- **Status:** OK.

### EPC (Energy Performance Certificates)

- **Source id:** `EPC`. England and Wales. Scotland has its own register, whose terms
  forbid automated scraping: it is never scraped. Northern Ireland is not supported.
- **Licence:** OGL v3.0 for everything **except address and postcode fields**. Those
  come under an Ordnance Survey and Royal Mail notice that permits their use "solely for
  purposes related to the energy performance of buildings". Other uses need an OS
  licence. Details: https://get-energy-performance-data.communities.gov.uk/guidance/licensing-restrictions
- **Attribution** (`epc/mod.rs`, `attributions()`, two entries):
  1. "Contains public sector information licensed under the Open Government Licence v3.0."
  2. `ADDRESS_NOTICE`: "Address data (address lines and postcode) is processed against
     Ordnance Survey's AddressBase Premium product, which incorporates Royal Mail's PAF
     database. MHCLG has published it with the consent of Ordnance Survey and Royal Mail
     Group Limited, who reserve all their respective copyright, database rights,
     trademarks and other intellectual property rights. Its use is permitted solely for
     purposes related to the energy performance of buildings."
  - The address picker also returns `ADDRESS_NOTICE_FULL`, the register's notice
    verbatim, as `address_notice`. It lists eight permitted purposes. Read it in
    `epc/mod.rs`.
- **TTL and retention:** 30 days, and the cache's ceiling for EPC is also 30 days, so
  there is **no stale-if-error window**: an expired entry is never served, even if the
  register is down. An entry is gone from the cache within 30 days of being fetched,
  and from Postgres within an hour after that (purge). A saved report holding an EPC card
  expires no later than 30 days after that card's data was fetched, and is deleted within
  the hour after ([Saved reports](#saved-reports)).
- **Restrictions:**
  - Address use is limited to energy-efficiency-related purposes (see decision 1 and the
    picker note).
  - The register's rate limit is 6,000 requests per 5 minutes per IP and token.
    Undercroft paces itself at 5,000 per 5 minutes.
  - Needs a token (`UNDERCROFT_EPC_TOKEN`). Without one the source is `NOT_CONFIGURED`.
- **Personal data:** see [Privacy](#privacy).
- **Status:** **Owner check needed**: decision 1, and the picker note.

### HM Land Registry: Price Paid Data

- **Source id:** `HMLR_PRICE_PAID`. England and Wales.
- **Licence:** OGL v3.0. The address fields derive from Royal Mail PAF through OS
  AddressBase Premium. Royal Mail and OS permit their use "for personal and/or
  non-commercial use" and to display them "for the purpose of providing residential
  property price information services". Other uses need Royal Mail's permission.
- **Attribution** (`price_paid/mod.rs`, two entries):
  1. HMLR's wording, year included: "Contains HM Land Registry data © Crown copyright
     and database right 2021. This data is licensed under the Open Government Licence v3.0."
  2. `ADDRESS_NOTICE`: "Price Paid Data contains address data processed against Ordnance
     Survey's AddressBase Premium product, which incorporates Royal Mail's PAF®
     database (Address Data). Royal Mail and Ordnance Survey permit the use of the
     Address Data for personal and/or non-commercial use, and to display it for the
     purpose of providing residential property price information services. Any other use
     of the Address Data needs Royal Mail's permission (address.management@royalmail.com)."
- **TTL and retention:** 7 days, 14 with the stale window. The cached sales include
  their addresses (paon, saon, street), which price paid cards show.
- **Restrictions:** whether Undercroft's use counts as "providing residential property
  price information services", or as non-commercial, is unconfirmed. SOURCES.md says to
  flag it before any commercial deployment.
- **Status:** **Owner check needed**: decision 1, and the Royal Mail address terms.

### Ofcom Connected Nations: broadband

- **Source id:** `OFCOM_BROADBAND`. UK-wide. Needs an approved subscription key
  (`UNDERCROFT_OFCOM_KEY`, one 32-character key). Without it: `NOT_CONFIGURED`.
- **Licence:** "Ofcom API terms of use 2025" (read 2026-12-11). Free, and commercial use
  is allowed (clause 3.1).
- **Attribution** (`broadband/mod.rs`, `attributions()`, two entries, required by clauses
  4.2.1 and 4.2.2):
  1. "Powered by Ofcom API", linked to the logo,
     `https://www.ofcom.org.uk/siteassets/resources/images/illustrations/logos/powered-by-ofcom-api.png`
  2. "The data displayed on broadband coverage availability uses source data from Ofcom.
     The predicted speeds provided in the API data are provided by the leading UK ISPs. We
     understand that Ofcom did not receive data for every premise in the UK and that Ofcom
     continue to work with industry to fill in the gaps. If no predictions are shown for
     your address this does not necessarily mean broadband is not available and we suggest
     that you check availability on the ISP websites. For further information about the
     Ofcom APIs read their FAQs."
  - The code emits the logo's address, not the image. A client that shows the data to
    people has to show the logo.
- **TTL and retention:** TTL 7 days (`broadband::TTL`, fixed in `Broadband::new`), plus
  the 7-day stale window, so an entry is gone 14 days after it was fetched.
  Clause 4.3.6 says anything cached for performance must be held "no longer than one
  month" and that you must not store the information to build a dataset of your own.
  What the code guarantees is that nothing is held longer than 30 days: the cache's
  ceiling for Ofcom (`DEFAULT_MAX_TTLS`) bounds the TTL and the stale window together,
  and `Broadband::with_ttl` cannot raise the TTL past `MAX_TTL`. Whether a flat 30 days
  always satisfies "one month" (February is shorter) is unconfirmed. The 14 days in
  practice is inside it.
  Only the UPRN and speeds are cached: the row's address text is not kept or shown.
  A saved report holding an Ofcom card expires no later than 14 days after that card's
  data was fetched, as long as the cache keeps it ([Saved reports](#saved-reports)).
  Whether a user's saved report counts as storage under 4.3.6 is decision 7.
- **Restrictions:**
  - 4.3.2: do not modify, translate or delete any portion of the information.
  - 4.3.4: use Ofcom's descriptors Basic, Superfast and Ultrafast as written.
  - 4.3.3: Basic tier is 100 calls a minute and 50,000 per rolling 28 days. Undercroft
    paces at 90 a minute, burst 10, and does not track the 28-day quota.
- **Status:** owner check needed for saved reports (decision 7). For the cache, nothing
  is recorded as open; the two cache points above are noted for completeness.

### Coal Authority: coal mining reporting area

- **Source id:** `COAL_AUTHORITY`. Great Britain; Northern Ireland is out of jurisdiction.
- **Licence:** OGL v3.0, with the caveat in decision 3.
- **Attribution** (`coal/mod.rs`): "Contains public sector information licensed under the
  Open Government Licence v3.0. Source: Coal Authority (Mining Remediation Authority)."
- **TTL and retention:** 30 days, 37 with the stale window.
- **Restrictions:** the areas are "subject to change" and mapped for planning, not for
  individual properties. Cards say so.
- **Status:** **Owner check needed**: decision 3.

### BGS and UKHSA: Indicative Atlas of Radon (bulk)

- **Source id:** `RADON`. Great Britain. Loaded by `undercroft ingest radon`.
- **Licence:** OGL v3.0. The 1 km Indicative Atlas is "free for commercial, research and
  public use under the Open Government Licence" (BGS dataset page). The premium tier on
  the same page is a different product and is not used.
- **Attribution** (`radon.rs` in `undercroft-ingest`, release GB v3, year 2022): "Contains
  British Geological Survey materials © UKRI 2022. Radon Potential classification UK
  Health Security Agency © Crown copyright 2022"
- **Retention:** the 242,326 grid squares stay until the next load. A release not in the
  ingest's known list is refused, so its acknowledgement is checked before use.
- **Restrictions:** none beyond the attribution. The atlas is indicative at 1 km.
- **Status:** OK.

### Defra: strategic noise maps, round 4

- **Source id:** `DEFRA_NOISE`. England only. Road and rail.
- **Licence:** OGL v3.0.
- **Attribution** (`noise/mod.rs`, the datasets' pages, verbatim): "© Department for
  Environment, Food & Rural Affairs copyright and/or database right 2023. All rights
  reserved."
- **TTL and retention:** 90 days, 97 with the stale window. The publication is fixed
  (2023-12-08) and the next round is about five years away.
- **Restrictions:** the service answers 429 at about 3 requests a second, so Undercroft
  uses at most 2. Cards say the data is modelled, not measured.
- **Status:** OK.

### PlanIt and the London Planning Datahub

- **Source id:** `PLANIT` (one source, card `development.applications`). Both parts are
  off by default.
- **Licence:** none published for either. `provenance.licence` is `No published licence`.
- **Attribution** (`planning_applications/mod.rs`, only for the parts switched on):
  - PlanIt: "Planning application data from UK PlanIt (planit.org.uk), collected from
    council planning registers." (linked to https://www.planit.org.uk/acknowledgements/)
  - Datahub: "Planning application data from the Planning London Datahub, supplied by the
    London boroughs to the Greater London Authority."
  - PlanIt's FAQ says no attribution is needed. The text above is what Undercroft
    chooses to show.
- **TTL and retention:** 24 hours, 8 days with the stale window. Applicant names are not
  read: PlanIt's applicant and agent fields are kept out of the request, and the
  Datahub's `_source` is filtered.
- **Restrictions:** PlanIt asks for one request a minute, a cap of about 300 a day, and
  bulk use between 18:00 and 06:00. Undercroft's client takes one request a minute and a
  300-a-day budget and never retries. The Datahub publishes no limit; Undercroft uses 2
  a second.
- **Status:** **Owner check needed**: decisions 5 and 6.

### Deprivation: English Indices of Deprivation 2025 and WIMD 2025 (bulk)

- **Source id:** `DEPRIVATION`. England (IMD) and Wales (WIMD). Loaded by
  `undercroft ingest imd` and `undercroft ingest wimd`.
- **Licence:** OGL v3.0. WIMD's own guidance sheet states OGL v3.0 (SOURCES.md).
- **Attribution** (`deprivation/mod.rs`, two entries):
  - "Contains public sector information licensed under the Open Government Licence v3.0:
    English Indices of Deprivation 2025, Ministry of Housing, Communities and Local
    Government."
  - "Contains public sector information licensed under the Open Government Licence v3.0:
    Welsh Index of Multiple Deprivation 2025, Welsh Government."
- **Retention:** until the next load.
- **Restrictions:** ranks must never be compared across nations. Scotland (SIMD) and
  Northern Ireland (NIMDM) are not loaded.
- **Status:** OK.

---

## Bulk datasets read through the ingest crate

`undercroft ingest <name>` downloads into `/data/` (gitignored) and loads PostGIS. The
registered names are `os-open-uprn`, `onsud`, `radon`, `police-archive`, `imd` and
`wimd`. Radon, the police archive and deprivation are covered above. The other two feed
the `?uprn=` lookup and the address picker.

### OS Open UPRN

- **Licence:** OS OpenData, under OGL v3.0 (`licence` in `os_open_uprn.rs`). The archive's
  own `licence.txt` words the attribution "Contains Ordnance Survey data © Crown
  copyright and database right 2026" and points to http://os.uk/opendata/licence.
- **Attribution** (`os_open_uprn.rs`, `YEAR` is the release year): "Contains OS data ©
  Crown copyright and database right YEAR"
- **Retention:** 41.7 million rows until the next release (about every 6 weeks). The data
  has coordinates and no address text.
- **Status:** OK.

### ONS UPRN Directory (ONSUD)

- **Licence:** OGL v3.0, under the ONS terms for UPRN products
  (https://www.ons.gov.uk/methodology/geography/licences). All four attributions are
  required.
- **Attribution** (`onsud.rs`, one string, `YEAR` is the release year): "Contains OS data
  © Crown copyright and database right YEAR; Contains Royal Mail data © Royal Mail
  copyright and database right YEAR; Contains GeoPlace data © Local Government
  Information House Limited copyright and database right YEAR; Source: Office for
  National Statistics licensed under the Open Government Licence v.3.0"
- **Retention:** 41.6 million rows until the next release. The data has UPRN, postcode
  and LSOA, and no address text.
- **Status:** OK.

---

## Privacy

Undercroft takes a postcode, and optionally a UPRN, and returns findings about the
property. It has no user accounts. Callers are identified by API key (5.1). For each
key the server stores a public id, a name, an optional rate, its dates and an Argon2id
hash of the secret. Requests are logged by route template, never with the key.

### EPC data is personal data

SOURCES.md records that EPC data counts as personal data under UK GDPR, which makes
Undercroft a data controller, and that retention must be kept to the cache TTL. This
file takes that as given and has not checked it against the licensing page.

What the code does about it:

- **Retention equals the TTL.** The EPC TTL is 30 days (`epc::TTL`) and the cache's
  ceiling for EPC is 30 days (`DEFAULT_MAX_TTLS`), which bounds the stale window as
  well. So EPC entries are never served after 30 days, and the purge job removes them
  from Postgres within an hour of that. A test (`the_ttl_is_within_the_caches_ceiling_for_epc`)
  keeps the TTL under the ceiling. Saved reports follow the same limit: one with an EPC
  card expires 30 days after the certificate was fetched ([Saved reports](#saved-reports)).
- **The address has one home in the code.** `epc::Address` holds the address and
  postcode and nothing else does. It cannot be serialised or displayed, and its `Debug`
  hides it. EPC cards never carry the address.
- **Where addresses do leave the service:** `GET /v1/postcodes/{postcode}/addresses` returns
  the register's address lines to the caller, with the full notice, sent as
  `Cache-Control: no-store`. Price paid compares the address internally and does not show
  it.
- **What is cached:** the postcode search and each certificate, as the register returned
  them (the search key holds the postcode or UPRN, the certificate key the certificate
  number), in memory and in `cache_entries`. The address lines are in those payloads.
- **Test fixtures** under `fixtures/epc/` keep the API's structure with fictional
  values, and a test guards them.
- **Not worked out in the repo:** what being a data controller requires of the service
  (a lawful basis, a privacy notice, how a person asks for their data to be dealt with).
  That is unconfirmed here and is for the owner.

### Other personal data

- **EA historic landfill:** the licence holder and operator fields are never requested.
  `site_name` and `site_add` are returned and can identify an individual's site
  (decision 2).
- **EA reservoir extents:** the undertaker is never requested, returned or cached.
- **Ofcom:** each row's address text is not kept or shown.
- **PlanIt and the Datahub:** applicant and agent fields are not read.
- **Price Paid:** sale addresses are shown on price paid cards and cached for 14 days. HMLR
  publishes them openly. Whether they are personal data here is unconfirmed.
- **Police archive:** no crime ids or free-text location columns are loaded.

### What Undercroft tells the upstreams

Every upstream is called with the shared User-Agent
`undercroft/<version> (+https://github.com/charles-niekirk/undercroft)`. From the cache
keys in the code, what a source is told about the property is:

- **The postcode:** postcodes.io, EPC (`search/postcode`), Price Paid, Ofcom (without the
  space).
- **The UPRN:** EPC (`search/uprn`), and certificate numbers from it.
- **A point:** planning.data, EA flood risk and extras, NRW, SEPA and the Coal Authority
  (to six decimal places, about 0.1 m, in the cache keys), and Defra noise (a small window
  of British National Grid metres around it). At postcode precision the point is the
  postcode's centre. With a UPRN it is the building's point from OS Open UPRN.
- **A rounded point:** PlanIt and the Datahub (four decimal places, about 10 m).
- **A 250 m grid cell's centre:** data.police.uk and the EA's live flood warnings, so
  neighbouring properties share cache entries.

### What the service logs

Checked in the tracing code (`tracing::` call sites in `crates`, `apps`), as of `a6f0ce6`.

- **Subscriber** (`undercroft-api/src/telemetry.rs`): `tracing_subscriber` `fmt`, JSON
  or pretty, to stdout (`fmt()` with no `with_writer`), filtered by `RUST_LOG` and defaulting to `info`. Nothing is
  logged to a file or sent on by the service itself.
- **Access log** (`router.rs`, `TraceLayer`): one span per request with the method, the
  **path** (not the query string), and the request id, and one `INFO` line per
  response. A report's `postcode` and `uprn` are query parameters, so a report request
  does not log them. The address picker's postcode is in its path.
- **No request body or header is logged.** No call site logs a `ReportContext`, a
  `ReportQuery`, an address or a token. The EPC and Ofcom clients log only that the key
  was rejected, with the status. The exceptions that do log a postcode, UPRN, location or
  certificate number are the follow-ups below.
- **The edge** (production, 5.5): nginx's access log records the client's IP address,
  the method, the route with any postcode or saved report id replaced by `{postcode}` or
  `{id}`, the status and timings, never a query string. Its error log holds nginx's own
  events; nginx quotes a request's full line (a postcode in the query, a saved report's
  id in the path) in errors about it, so the locations that proxy to the API log
  nothing below `crit`, which no request causes. Both rotate at 3 × 10 MB. See RUNBOOK.md, "Logs and metrics".
- **What is logged on failure** (`warn` and `error`): the source id, the layer or
  dataset, the upstream's error, the cache key, counts, and ages. The follow-ups
  below say which of these carry a postcode, UPRN or location.

**Follow-ups: places that log a postcode, UPRN or location.** None is changed in this
PR. Each is more than an operator needs to see a failure, in the repo's own terms
("no query logging of postcodes beyond operational needs"):

1. **Cache keys in warnings.** `undercroft-cache/src/cache.rs` logs `key = %key.key` in
   its `warn` and `error` lines (L2 read, write and timeout failures, a payload that
   cannot be cached, a stale entry served at the deadline, a flight that ran too long,
   a fetch served stale). `undercroft-engine/src/source.rs` ("upstream fetch failed")
   logs the same key. The keys hold the postcode (EPC `search/postcode/v1/{postcode}`,
   Price Paid and Ofcom `postcode/v1/…`), the UPRN (EPC `search/uprn/v1/…`), certificate
   numbers (EPC `certificate/v1/…`) and coordinates to six decimals (planning, EA
   extras, NRW, SEPA, noise, and PlanIt to four). Logging the source and the kind of key
   would be enough.
2. **Request URLs inside error text.** Warnings print `ErrorChain(err)`, which walks the
   error's causes. `UpstreamError::Transport` wraps a `reqwest::Error`, and
   reqwest 0.13.5's `Display` appends " for url (…)"
   (`reqwest-0.13.5/src/error.rs:301`) unless the URL was stripped, and the repo has no
   `without_url` call. So a transport failure (a refused connection, a reset, a DNS
   error) can log the full upstream URL, which carries the point (`lat`, `lng`, a
   bounding box), the postcode (Ofcom's path, EPC's query) or the UPRN. Sites:
   `engine.rs` ("source failed"), `source.rs`, and each source's own layer failure
   warning. This was found by reading reqwest's source and the call sites. It was not
   reproduced by running a failing request.
3. **The address picker's path.** `/v1/postcodes/{postcode}/addresses` puts the postcode
   in the path, which the access log records on every request (and on every event
   inside the request's span). A report's does not. Logging the route template instead
   of the path would fix it.
4. **EPC certificate numbers.** `undercroft-sources/src/epc/client.rs` logs a
   `certificate_number` (when it parses as one) in the "skipped an EPC search record that
   could not be read" warning. It leaves out the error's text on purpose, because that can
   quote the address, but the number identifies a certificate and so a property.
5. **The address picker's EPC failure.** `undercroft-api/src/addresses.rs` (`reason`) logs
   `ErrorChain(err)` when the register does not list a postcode. This is the same as
   item 2, and it is one place where the URL would carry the postcode (EPC's search
   query).
6. **Test and recording modes only.** `undercroft-upstream/src/fixtures.rs` logs the
   fixture key, a redacted URL with query values, when a fixture is missing or recorded.
   It runs only with `UNDERCROFT_FIXTURES=replay` or `record`.

Not a privacy matter but worth knowing: the in-memory report cache and the `cache_entries`
table are keyed by postcode and UPRN, so anyone with database access can see what has
been looked up in the last 14 to 37 days (EPC 30, price paid and Ofcom 14, postcodes.io 37). The cache is not a query log, but it works as a
partial one. The `saved_reports` table likewise holds each saved report's postcode and
UPRN (in its `query`) for up to 30 days, the row id of the API key that saved it
(`saved_by`), and only a hash of its id.
Saved report ids, like postcodes and UPRNs, are never logged: the access log has the route
template `/v1/reports/{id}`.

---

## Not used

These were looked at and are deliberately not in Undercroft (SOURCES.md):

- **Scotland's EPC register:** its terms forbid automated scraping.
- **Northern Ireland flood maps (DfI):** not openly licensed. Land & Property Services
  sells them. Northern Ireland stays `OUT_OF_JURISDICTION` for flood.
- **OS Places and OS GB Address:** premium products. Addresses come from EPC.
- **The BGS radon "premium access" tier:** a different, licensed product.
- **NRW Flood Map for Planning:** suspended by NRW, and not comparable with the
  likelihood cards.
- **Council tax band, cladding, contaminated land, lease length and ground rent,
  subsidence, Japanese knotweed:** no open data at property level.
