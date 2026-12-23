ALTER TABLE workflow_runs DROP CONSTRAINT workflow_runs_status_check;
ALTER TABLE workflow_runs ADD CONSTRAINT workflow_runs_status_check CHECK (
    status IN (
        'pending',
        'running',
        'awaiting_approval',
        'waiting_for_pull_request_approval',
        'succeeded',
        'failed',
        'cancelled'
    )
);

ALTER TABLE node_executions DROP CONSTRAINT node_executions_status_check;
ALTER TABLE node_executions ADD CONSTRAINT node_executions_status_check CHECK (
    status IN (
        'pending',
        'running',
        'awaiting_approval',
        'waiting_for_pull_request_approval',
        'succeeded',
        'failed'
    )
);

CREATE TABLE pull_request_approval_gates (
    run_id uuid NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
    node_id text NOT NULL,
    repository text NOT NULL,
    pull_request_number bigint NOT NULL CHECK (pull_request_number > 0),
    pull_request_url text NOT NULL,
    expected_head_sha text NOT NULL,
    required_approvals integer NOT NULL CHECK (required_approvals > 0),
    require_status_checks boolean NOT NULL,
    allow_draft boolean NOT NULL,
    status text NOT NULL DEFAULT 'waiting' CHECK (status IN ('waiting', 'satisfied')),
    last_observation jsonb,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    satisfied_at timestamptz,
    PRIMARY KEY (run_id, node_id),
    CHECK (
        (status = 'waiting' AND satisfied_at IS NULL)
        OR (status = 'satisfied' AND satisfied_at IS NOT NULL)
    )
);

CREATE INDEX pull_request_approval_gates_waiting_idx
    ON pull_request_approval_gates (created_at)
    WHERE status = 'waiting';
