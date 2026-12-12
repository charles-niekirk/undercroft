-- Saved report snapshots (5.3): `POST /v1/reports` saves one, and
-- `GET /v1/reports/{id}` returns it until it expires.
--
-- A snapshot's id is `rpt_` and 48 hex digits (192 bits from the OS CSPRNG),
-- shown once to the client that saved it. Only its SHA-256 is stored, so this
-- table cannot be read back into working links.
--
-- `expires_at` is no later than the strictest retention limit among the
-- snapshot's cards: Ofcom 14 days and EPC 30 days from when each was fetched,
-- as long as the cache keeps them (docs/DATA-LICENCES.md). Past it, a snapshot
-- is never served, and the purge job in `serve` deletes its row.
CREATE TABLE saved_reports (
    id_hash    bytea       PRIMARY KEY CHECK (length(id_hash) = 32),
    -- The report exactly as it was served: `json`, not `jsonb`, keeps its text.
    report     json        NOT NULL,
    saved_at   timestamptz NOT NULL,
    -- The API key that saved it, for per-key quotas and clean-up. NULL when
    -- the server does not require keys (UNDERCROFT_REQUIRE_API_KEY=false).
    saved_by   bigint      REFERENCES api_keys (id) ON DELETE SET NULL,
    expires_at timestamptz NOT NULL,
    CHECK (saved_at < expires_at)
);

-- For the purge job.
CREATE INDEX saved_reports_expires_at_idx ON saved_reports (expires_at);
-- For counting and clearing one key's saved reports.
CREATE INDEX saved_reports_saved_by_idx ON saved_reports (saved_by);
