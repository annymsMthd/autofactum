CREATE TABLE candidate_test_intakes (
    run_id uuid NOT NULL,
    node_id text NOT NULL,
    intake_sha256 bytea NOT NULL CHECK (octet_length(intake_sha256) = 32),
    PRIMARY KEY (run_id, node_id),
    FOREIGN KEY (run_id, node_id)
        REFERENCES node_executions(run_id, node_id) ON DELETE CASCADE
);

CREATE TABLE candidate_test_receipts (
    run_id uuid NOT NULL,
    node_id text NOT NULL,
    receipt jsonb NOT NULL CHECK (jsonb_typeof(receipt) = 'object'),
    PRIMARY KEY (run_id, node_id),
    FOREIGN KEY (run_id, node_id)
        REFERENCES candidate_test_intakes(run_id, node_id) ON DELETE CASCADE
);
