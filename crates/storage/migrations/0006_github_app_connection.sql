CREATE TABLE github_app_connections (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    app_id bigint NOT NULL CHECK (app_id > 0),
    app_slug text NOT NULL CHECK (app_slug <> ''),
    installation_id bigint CHECK (installation_id > 0),
    repositories jsonb NOT NULL DEFAULT '[]'::jsonb,
    pem_sha256 bytea NOT NULL CHECK (octet_length(pem_sha256) = 32),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (jsonb_typeof(repositories) = 'array')
);

CREATE TABLE github_app_setup_states (
    state_sha256 bytea PRIMARY KEY CHECK (octet_length(state_sha256) = 32),
    origin text NOT NULL CHECK (origin <> ''),
    expires_at timestamptz NOT NULL,
    consumed_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX github_app_setup_states_expiry_idx
    ON github_app_setup_states (expires_at)
    WHERE consumed_at IS NULL;
