CREATE TABLE model_provider_connections (
    provider text PRIMARY KEY CHECK (provider <> ''),
    base_url text NOT NULL CHECK (base_url <> ''),
    selected_model text NOT NULL CHECK (selected_model <> ''),
    secret_sha256 bytea NOT NULL CHECK (octet_length(secret_sha256) = 32),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
