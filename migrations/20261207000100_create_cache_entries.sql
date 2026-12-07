-- L2 cache for decoded upstream payloads (undercroft-cache). Payloads, not
-- cards, are stored, so classifier changes apply without refetching.
--
-- An entry is fresh until `expires_at`, and may be served as stale (only when
-- the upstream fetch fails) until `stale_until`. Past `stale_until` it is never
-- served and the purge job deletes it.
CREATE TABLE cache_entries (
    source      text        NOT NULL,
    key         text        NOT NULL,
    payload     jsonb       NOT NULL,
    fetched_at  timestamptz NOT NULL,
    expires_at  timestamptz NOT NULL,
    stale_until timestamptz NOT NULL,
    -- The data's own date (crime month, dataset release), if it has one.
    data_as_of  date,
    PRIMARY KEY (source, key),
    CHECK (fetched_at <= expires_at AND expires_at <= stale_until)
);

-- For the purge job: rows past their stale window, and rows older than
-- their source's TTL ceiling.
CREATE INDEX cache_entries_stale_until_idx ON cache_entries (stale_until);
CREATE INDEX cache_entries_source_fetched_at_idx ON cache_entries (source, fetched_at);
