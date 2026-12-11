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

## `police-archive/`

From data.police.uk's October 2026 archive (`2026-10.zip`, MD5
`a0897895844ccbc873e21309c805371f`): every street crime within 1.7 km of the
middle of the 250 m grid cell around GL20 5SL (Tewkesbury, 51.991875,
−2.159388) in the 24 months November 2024 to October 2026, 1,917 rows from
Gloucestershire and the five other forces with a crime placed there. Also
three rows of October 2024 (outside the window, so not loaded) and of the
October 2026 Gloucestershire outcomes and stop-and-search files (not read).
Rows are as published except the `Crime ID`, which is never read and is
blanked, as anti-social behaviour's already is.

`fixtures/police_uk/get-data-police-uk-api-crimes-street-all-crime-ad537dbdaa6a.json`
is the API's answer for the same cell centre and March 2026, recorded on
2026-12-11, for the test that the two count alike.

Contains public sector information from data.police.uk licensed under the Open
Government Licence v3.0.

## `imd/`

From the English Indices of Deprivation 2025, File 7 as corrected on 17 November
2025 (`File_7_IoD2025_All_Ranks_Scores_Deciles_Population_Denominators.csv`, MD5
`5d2f8d8e5c944a9be5a2ca691062fb8a`): the header and five rows (City of London
001A, Bath and North East Somerset 007A and 007B, Tewkesbury 001E and 002D). The
full file is 9.9 MB, so the tests add made-up rows for the other 33,750 LSOAs.

Contains public sector information licensed under the Open Government Licence
v3.0.

## `wimd/`

The WIMD 2025 ranks spreadsheet as published on 26 November 2025
(`wimd-2025-index-and-domain-ranks-by-small-area.ods`, 242 KB, MD5
`3c8deda9da30194d973abe048f4f82c8`), rewritten without its styling to 86 KB.
The loader needs every one of the 1,917 LSOAs, so every row is still there, with
its real values. What was dropped: the guidance sheet, every style, and the
deciles sheet's quintile and quartile columns. Each numeric cell keeps its value
but not its displayed text.

Contains public sector information licensed under the Open Government Licence
v3.0.
