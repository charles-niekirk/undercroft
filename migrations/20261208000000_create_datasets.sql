-- Bulk datasets loaded by `undercroft ingest` (undercroft-ingest): one row per
-- dataset, describing the release that is live now. The loader writes it in
-- the same transaction that swaps the dataset's table in, so the two always
-- agree. The dataset tables themselves are created by the loader, not here.
CREATE TABLE datasets (
    name        text        PRIMARY KEY,
    version     text        NOT NULL,
    licence     text        NOT NULL,
    attribution text        NOT NULL,
    loaded_at   timestamptz NOT NULL,
    row_count   bigint      NOT NULL CHECK (row_count >= 0)
);
