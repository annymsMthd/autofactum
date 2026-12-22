CREATE TABLE provider_operations (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
    node_id text NOT NULL,
    provider text NOT NULL CHECK (provider IN ('github')),
    idempotency_key text NOT NULL,
    action_sha256 bytea NOT NULL CHECK (octet_length(action_sha256) = 32),
    status text NOT NULL DEFAULT 'planned' CHECK (
        status IN ('planned', 'succeeded')
    ),
    request jsonb NOT NULL,
    response jsonb,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (provider, idempotency_key)
);

CREATE INDEX provider_operations_run_node_idx
    ON provider_operations (run_id, node_id);
