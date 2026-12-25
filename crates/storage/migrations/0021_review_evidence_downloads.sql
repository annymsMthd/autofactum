-- Only the exact-candidate worker records publication, with node success.
CREATE TABLE candidate_evidence_publications (
    run_id uuid PRIMARY KEY,
    node_id text NOT NULL,
    repository text NOT NULL,
    pull_request_number bigint NOT NULL CHECK (pull_request_number > 0),
    head_sha text NOT NULL CHECK (head_sha ~ '^[a-f0-9]{40}$'),
    action_sha256 bytea NOT NULL CHECK (octet_length(action_sha256) = 32),
    record_sha256 bytea NOT NULL CHECK (octet_length(record_sha256) = 32),
    FOREIGN KEY (run_id, node_id) REFERENCES node_executions(run_id, node_id) ON DELETE CASCADE
);

-- Operator-provisioned, independently revocable reader grants. No API writes.
CREATE TABLE candidate_evidence_read_grants (
    token_sha256 bytea NOT NULL CHECK (octet_length(token_sha256) = 32),
    run_id uuid NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
    repository text NOT NULL,
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (token_sha256, run_id, repository)
);
