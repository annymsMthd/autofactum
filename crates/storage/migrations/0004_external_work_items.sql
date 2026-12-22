CREATE TABLE external_work_items (
    id uuid PRIMARY KEY,
    provider text NOT NULL CHECK (provider IN ('github')),
    repository text NOT NULL,
    external_id text NOT NULL,
    issue_number bigint NOT NULL CHECK (issue_number > 0),
    title text NOT NULL,
    body text NOT NULL,
    labels jsonb NOT NULL,
    source jsonb NOT NULL,
    run_id uuid NOT NULL REFERENCES workflow_runs(id),
    status_comment_sent boolean NOT NULL DEFAULT false,
    imported_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (provider, repository, external_id)
);

CREATE INDEX external_work_items_run_id_idx
    ON external_work_items (run_id);
