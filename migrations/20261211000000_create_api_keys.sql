-- Client API keys (5.1), managed with `undercroft keys create|list|revoke`.
--
-- A key reads `uc_live_<public_id>_<secret>`. The public id is stored in
-- clear so a request finds its row with one indexed lookup; the secret is
-- stored only as an Argon2id hash (a PHC string). The full key is shown once,
-- when it is created, and cannot be recovered from this table.
CREATE TABLE api_keys (
    id          bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    public_id   text        NOT NULL UNIQUE CHECK (public_id ~ '^[0-9a-f]{12}$'),
    name        text        NOT NULL CHECK (length(name) BETWEEN 1 AND 200),
    secret_hash text        NOT NULL CHECK (secret_hash LIKE '$argon2id$%'),
    -- Requests a minute this key may make to /v1 (and its burst). NULL means
    -- the server's UNDERCROFT_API_KEY_RATE_PER_MINUTE.
    rate_per_minute integer CHECK (rate_per_minute > 0),
    created_at  timestamptz NOT NULL DEFAULT now(),
    -- Set once by `keys revoke`; a revoked key never authenticates again.
    revoked_at  timestamptz
);
