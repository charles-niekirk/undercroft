# Bulk dataset samples

Small samples of the bulk datasets `undercroft ingest` loads, for the
`undercroft-ingest` tests. They are cut from the real release files, keeping the
exact headers, byte order mark and CRLF line endings. The tests zip each
directory at run time, laid out as the real release archive is.

Never commit a full release: `undercroft ingest` downloads those into `/data/`,
which is gitignored.

## `os-open-uprn/`

From OS Open UPRN 2026-10 (`osopenuprn_202610_csv.zip`): `licence.txt` and
`versions.txt` as published, and the 1,081 rows of `osopenuprn_202610.csv` whose
UPRNs are in the ONSUD sample below.

Contains OS data © Crown copyright and database right 2026. OS OpenData, under
the [Open Government Licence v3.0](https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/).

## `onsud/`

From ONSUD September 2026, epoch 128 (`ONSUD_LATEST.zip` on the ONS Open
Geography Portal): `Data/` rows for three postcode sectors and one postcode from
each of the other eight regions, with every column of the real files. ONSUD
loads need a file for each of the 11 regions.

| File | Rows | Postcodes |
| --- | --- | --- |
| `Data/ONSUD_E128_SEP_2026_SW.csv` | 403 | BA1 1LN and the first BA1 1A–BA1 1B units (Bath) |
| `Data/ONSUD_E128_SEP_2026_WA.csv` | 330 | the first CF10 1A units (Cardiff), plus 5 UPRNs with no postcode |
| `Data/ONSUD_E128_SEP_2026_SC.csv` | 315 | the first EH1 1A–EH1 1B units (Edinburgh) |
| `Data/ONSUD_E128_SEP_2026_EE.csv` | 4 | CB2 1AD (Cambridge) |
| `Data/ONSUD_E128_SEP_2026_EM.csv` | 4 | NG1 1AQ (Nottingham) |
| `Data/ONSUD_E128_SEP_2026_LN.csv` | 8 | SW1A 1BA (Westminster) |
| `Data/ONSUD_E128_SEP_2026_NE.csv` | 2 | NE1 1AD (Newcastle) |
| `Data/ONSUD_E128_SEP_2026_NW.csv` | 2 | M1 1AS (Manchester) |
| `Data/ONSUD_E128_SEP_2026_SE.csv` | 4 | BN1 1AA (Brighton) |
| `Data/ONSUD_E128_SEP_2026_WM.csv` | 4 | B1 1AY (Birmingham) |
| `Data/ONSUD_E128_SEP_2026_YH.csv` | 5 | LS1 1NS (Leeds) |

Contains OS data © Crown copyright and database right 2026; Contains Royal Mail
data © Royal Mail copyright and database right 2026; Contains GeoPlace data © Local
Government Information House Limited copyright and database right 2026; Source:
Office for National Statistics licensed under the Open Government Licence v.3.0.

## `radon/`

From the BGS/UKHSA Indicative Atlas of Radon for Great Britain, version 3
(`Radon_indicative_atlas_GB_v3_ESRI.zip`, the free shapefile download): 76 of
its 242,326 1 km squares, as the real `.shp`, `.shx`, `.dbf`, `.prj` and `.cpg`
files with their records copied byte for byte. They are the 49 squares around
central Bath (BNG 372–378 km east, 162–168 km north), four of each class,
one square with no neighbours, and a class 6 square beside a class 1 one. The
release's other files (the colour table, layer file, spatial index and user
guide) are left out.

Contains British Geological Survey materials © UKRI 2022. Radon Potential
classification UK Health Security Agency © Crown copyright 2022. Under the
[Open Government Licence v3.0](https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/).
