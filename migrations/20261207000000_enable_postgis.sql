-- PostGIS backs the geometry columns of the L2 cache and the bulk datasets
-- (OS Open UPRN, ONSUD, police archives). The postgis/postgis image already
-- creates it in its default database; managed Postgres does not.
CREATE EXTENSION IF NOT EXISTS postgis;
