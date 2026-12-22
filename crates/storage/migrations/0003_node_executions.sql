ALTER TABLE workflow_runs
    ADD COLUMN next_event_sequence bigint;

UPDATE workflow_runs AS run
SET next_event_sequence = COALESCE(
    (
        SELECT max(event.sequence) + 1
        FROM run_events AS event
        WHERE event.run_id = run.id
    ),
    1
);

ALTER TABLE workflow_runs
    ALTER COLUMN next_event_sequence SET NOT NULL,
    ALTER COLUMN next_event_sequence SET DEFAULT 2,
    ADD CONSTRAINT workflow_runs_next_event_sequence_positive
        CHECK (next_event_sequence > 0);

CREATE TABLE node_executions (
    run_id uuid NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
    node_id text NOT NULL,
    status text NOT NULL DEFAULT 'pending' CHECK (
        status IN ('pending', 'running', 'awaiting_approval', 'succeeded', 'failed')
    ),
    attempt integer NOT NULL DEFAULT 0 CHECK (attempt >= 0),
    output jsonb,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (run_id, node_id)
);

ALTER TABLE approval_requests
    ADD CONSTRAINT approval_requests_run_node_unique UNIQUE (run_id, node_id);
