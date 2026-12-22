CREATE TABLE blueprint_versions (
    id uuid PRIMARY KEY,
    name text NOT NULL,
    version text NOT NULL,
    definition jsonb NOT NULL,
    content_sha256 bytea NOT NULL CHECK (octet_length(content_sha256) = 32),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (name, version),
    UNIQUE (content_sha256)
);

CREATE TABLE workflow_runs (
    id uuid PRIMARY KEY,
    blueprint_version_id uuid NOT NULL REFERENCES blueprint_versions(id),
    status text NOT NULL CHECK (
        status IN (
            'pending',
            'running',
            'awaiting_approval',
            'succeeded',
            'failed',
            'cancelled'
        )
    ),
    input jsonb NOT NULL,
    input_sha256 bytea NOT NULL CHECK (octet_length(input_sha256) = 32),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE run_events (
    run_id uuid NOT NULL REFERENCES workflow_runs(id),
    sequence bigint NOT NULL CHECK (sequence > 0),
    kind text NOT NULL,
    payload jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (run_id, sequence)
);

CREATE TABLE approval_requests (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES workflow_runs(id),
    node_id text NOT NULL,
    policy text NOT NULL,
    action_sha256 bytea NOT NULL CHECK (octet_length(action_sha256) = 32),
    status text NOT NULL DEFAULT 'pending' CHECK (
        status IN ('pending', 'approved', 'rejected', 'expired')
    ),
    requested_at timestamptz NOT NULL DEFAULT now(),
    decided_at timestamptz,
    decided_by text,
    expires_at timestamptz NOT NULL,
    CHECK (
        (status = 'pending' AND decided_at IS NULL AND decided_by IS NULL)
        OR
        (status <> 'pending' AND decided_at IS NOT NULL AND decided_by IS NOT NULL)
    )
);

CREATE INDEX workflow_runs_status_created_at_idx
    ON workflow_runs (status, created_at);

CREATE INDEX approval_requests_pending_idx
    ON approval_requests (expires_at)
    WHERE status = 'pending';
