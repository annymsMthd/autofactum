ALTER TABLE node_executions
    ADD COLUMN output_schema_sha256 bytea CHECK (
        output_schema_sha256 IS NULL OR octet_length(output_schema_sha256) = 32
    ),
    ADD COLUMN runtime_sha256 bytea CHECK (
        runtime_sha256 IS NULL OR octet_length(runtime_sha256) = 32
    );

CREATE TABLE automation_settings (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    target_repository text NOT NULL CHECK (target_repository <> ''),
    workflow_repository text NOT NULL CHECK (workflow_repository <> ''),
    workflow_path text NOT NULL CHECK (workflow_path <> ''),
    workflow_ref text NOT NULL CHECK (workflow_ref <> ''),
    updated_at timestamptz NOT NULL DEFAULT now()
);
