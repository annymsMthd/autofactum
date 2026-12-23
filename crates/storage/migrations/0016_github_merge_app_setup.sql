-- Expand-only guided onboarding state for the separate GitHub merge App.
CREATE TABLE github_merge_app_setup_states (
    state_sha256 bytea PRIMARY KEY CHECK (octet_length(state_sha256) = 32),
    origin text NOT NULL CHECK (origin <> ''),
    expires_at timestamptz NOT NULL,
    consumed_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX github_merge_app_setup_states_expiry_idx
    ON github_merge_app_setup_states (expires_at) WHERE consumed_at IS NULL;

CREATE TABLE github_merge_app_candidates (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    app_id bigint NOT NULL CHECK (app_id > 0),
    app_slug text NOT NULL CHECK (app_slug <> ''),
    installation_id bigint CHECK (installation_id > 0),
    pem_sha256 bytea NOT NULL CHECK (octet_length(pem_sha256) = 32),
    secret_suffix text NOT NULL CHECK (secret_suffix ~ '^[a-zA-Z0-9_-]{16,128}$'),
    expires_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
