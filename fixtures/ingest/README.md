# Bulk dataset samples

Small samples of the bulk datasets `undercroft ingest` loads, for the
`undercroft-ingest` tests. They are cut from the real release files, keeping the
exact headers, byte order mark and CRLF line endings. The tests zip each
directory at run time, laid out as the real release archive is.

Never commit a full release: `undercroft ingest` downloads those into `/data/`,
which is gitignored.

## `os-open-uprn/`

From OS Open UPRN 2026-10 (`osopenuprn_202610_csv.zip`): `licence.txt` and
`versions.txt` as published, and the 1,048 rows of `osopenuprn_202610.csv` whose
UPRNs are in the ONSUD sample below.

Contains OS data © Crown copyright and database right 2026. OS OpenData, under
the [Open Government Licence v3.0](https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/).

## `onsud/`

From ONSUD September 2026, epoch 128 (`ONSUD_LATEST.zip` on the ONS Open
Geography Portal): the `Data/` rows for three postcode sectors, with every column
of the real files.

| File | Rows | Postcodes |
| --- | --- | --- |
| `Data/ONSUD_E128_SEP_2026_SW.csv` | 403 | BA1 1LN and the first BA1 1A–BA1 1B units (Bath) |
| `Data/ONSUD_E128_SEP_2026_WA.csv` | 330 | the first CF10 1A units (Cardiff), plus 5 UPRNs with no postcode |
| `Data/ONSUD_E128_SEP_2026_SC.csv` | 315 | the first EH1 1A–EH1 1B units (Edinburgh) |

Contains OS data © Crown copyright and database right 2026; Contains Royal Mail
data © Royal Mail copyright and database right 2026; Contains GeoPlace data © Local
Government Information House Limited copyright and database right 2026; Source:
Office for National Statistics licensed under the Open Government Licence v.3.0.
