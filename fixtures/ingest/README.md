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
