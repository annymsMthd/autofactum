-- Expand-only schema for provider-neutral human approval. Existing approval tables
-- remain available to the previous application version during rolling deployment.

CREATE TABLE discord_connections (
    id text PRIMARY KEY CHECK (id <> ''),
    application_id text NOT NULL CHECK (application_id ~ '^[0-9]{1,20}$'),
    public_key bytea NOT NULL CHECK (octet_length(public_key) = 32),
    bot_token_sha256 bytea NOT NULL CHECK (octet_length(bot_token_sha256) = 32),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE human_identities (
    id uuid PRIMARY KEY,
    display_name text NOT NULL CHECK (display_name <> ''),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE provider_identity_links (
    provider text NOT NULL CHECK (provider IN ('discord', 'github')),
    provider_subject text NOT NULL CHECK (provider_subject <> ''),
    human_identity_id uuid NOT NULL REFERENCES human_identities(id),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (provider, provider_subject),
    UNIQUE (provider, human_identity_id)
);

CREATE TABLE human_approval_gates (
    run_id uuid NOT NULL,
    node_id text NOT NULL,
    contract_version text NOT NULL,
    policy_version text NOT NULL CHECK (policy_version <> ''),
    subject jsonb NOT NULL,
    subject_sha256 bytea NOT NULL CHECK (octet_length(subject_sha256) = 32),
    repository text,
    pull_request_number bigint CHECK (pull_request_number > 0),
    expected_head_sha text,
    status text NOT NULL DEFAULT 'waiting'
        CHECK (status IN ('waiting', 'satisfied', 'rejected')),
    last_mismatch_reason text,
    created_at timestamptz NOT NULL DEFAULT now(),
    satisfied_at timestamptz,
    PRIMARY KEY (run_id, node_id),
    FOREIGN KEY (run_id, node_id)
        REFERENCES node_executions(run_id, node_id) ON DELETE CASCADE,
    CHECK (
        (repository IS NULL AND pull_request_number IS NULL AND expected_head_sha IS NULL)
        OR
        (repository IS NOT NULL AND pull_request_number IS NOT NULL
            AND expected_head_sha ~ '^[0-9a-fA-F]{40}$')
    ),
    CHECK (
        (status = 'satisfied' AND satisfied_at IS NOT NULL)
        OR (status <> 'satisfied' AND satisfied_at IS NULL)
    )
);

CREATE INDEX human_approval_gates_waiting_idx
    ON human_approval_gates (created_at)
    WHERE status = 'waiting';

CREATE TABLE provider_deliveries (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
    node_id text NOT NULL,
    provider text NOT NULL CHECK (provider IN ('discord', 'github')),
    connection_id text NOT NULL CHECK (connection_id <> ''),
    idempotency_key text NOT NULL CHECK (idempotency_key <> ''),
    destination jsonb NOT NULL,
    request_sha256 bytea NOT NULL CHECK (octet_length(request_sha256) = 32),
    provider_message_id text,
    status text NOT NULL DEFAULT 'reserved'
        CHECK (status IN ('reserved', 'succeeded', 'failed')),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (provider, idempotency_key),
    UNIQUE (provider, connection_id, provider_message_id),
    FOREIGN KEY (run_id, node_id)
        REFERENCES node_executions(run_id, node_id) ON DELETE CASCADE,
    CHECK (status <> 'succeeded' OR provider_message_id IS NOT NULL)
);

CREATE TABLE provider_interactions (
    id uuid PRIMARY KEY,
    provider text NOT NULL CHECK (provider IN ('discord', 'github')),
    connection_id text NOT NULL CHECK (connection_id <> ''),
    provider_interaction_id text NOT NULL CHECK (provider_interaction_id <> ''),
    provider_message_id text,
    guild_id text,
    channel_id text,
    thread_id text,
    provider_subject text NOT NULL CHECK (provider_subject <> ''),
    kind text NOT NULL CHECK (kind <> ''),
    received_at timestamptz NOT NULL DEFAULT now(),
    consumed_at timestamptz,
    outcome text,
    UNIQUE (provider, connection_id, provider_interaction_id)
);

CREATE TABLE approval_attestations (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL,
    node_id text NOT NULL,
    repository text,
    pull_request_number bigint CHECK (pull_request_number > 0),
    expected_head_sha text,
    subject_sha256 bytea NOT NULL CHECK (octet_length(subject_sha256) = 32),
    policy_version text NOT NULL CHECK (policy_version <> ''),
    human_identity_id uuid NOT NULL REFERENCES human_identities(id),
    source_adapter text NOT NULL CHECK (source_adapter IN ('discord', 'github')),
    provider_subject text NOT NULL CHECK (provider_subject <> ''),
    provider_interaction_id text NOT NULL CHECK (provider_interaction_id <> ''),
    decision text NOT NULL CHECK (decision IN ('approve', 'reject')),
    decided_at timestamptz NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (run_id, node_id)
        REFERENCES human_approval_gates(run_id, node_id) ON DELETE RESTRICT,
    UNIQUE (source_adapter, provider_interaction_id),
    CHECK (
        (repository IS NULL AND pull_request_number IS NULL AND expected_head_sha IS NULL)
        OR
        (repository IS NOT NULL AND pull_request_number IS NOT NULL
            AND expected_head_sha ~ '^[0-9a-fA-F]{40}$')
    )
);

CREATE INDEX approval_attestations_gate_idx
    ON approval_attestations (run_id, node_id, decided_at);

CREATE FUNCTION reject_approval_attestation_mutation()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'approval attestations are immutable';
END;
$$;

CREATE TRIGGER approval_attestations_immutable_update
    BEFORE UPDATE ON approval_attestations
    FOR EACH ROW EXECUTE FUNCTION reject_approval_attestation_mutation();

CREATE TRIGGER approval_attestations_immutable_delete
    BEFORE DELETE ON approval_attestations
    FOR EACH ROW EXECUTE FUNCTION reject_approval_attestation_mutation();

CREATE TABLE github_merge_executions (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
    node_id text NOT NULL,
    repository text NOT NULL CHECK (repository <> ''),
    pull_request_number bigint NOT NULL CHECK (pull_request_number > 0),
    expected_head_sha text NOT NULL CHECK (expected_head_sha ~ '^[0-9a-fA-F]{40}$'),
    approval_attestation_id uuid NOT NULL REFERENCES approval_attestations(id),
    idempotency_key text NOT NULL UNIQUE CHECK (idempotency_key <> ''),
    status text NOT NULL DEFAULT 'reserved'
        CHECK (status IN ('reserved', 'succeeded', 'failed')),
    provider_request_id text,
    merge_sha text,
    failure_reason text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    completed_at timestamptz,
    UNIQUE (run_id, node_id),
    CHECK (
        (status = 'succeeded' AND merge_sha IS NOT NULL AND completed_at IS NOT NULL)
        OR (status <> 'succeeded' AND merge_sha IS NULL)
    )
);
