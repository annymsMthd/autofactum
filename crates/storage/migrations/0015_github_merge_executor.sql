-- Expand-only durable state for the governed exact-head GitHub merge executor.
-- The previous application version may ignore these additions during rollback.

CREATE TABLE github_merge_app_connections (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    app_id bigint NOT NULL CHECK (app_id > 0),
    app_slug text NOT NULL CHECK (app_slug <> ''),
    installation_id bigint NOT NULL CHECK (installation_id > 0),
    repositories jsonb NOT NULL DEFAULT '[]'::jsonb,
    provider_subject text NOT NULL CHECK (provider_subject <> ''),
    pem_sha256 bytea NOT NULL CHECK (octet_length(pem_sha256) = 32),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (jsonb_typeof(repositories) = 'array')
);

ALTER TABLE github_merge_executions
    DROP CONSTRAINT github_merge_executions_status_check,
    ADD COLUMN required_checks jsonb NOT NULL DEFAULT '[]'::jsonb,
    ADD COLUMN observed_head_sha text CHECK (
        observed_head_sha IS NULL OR observed_head_sha ~ '^[0-9a-fA-F]{40}$'
    ),
    ADD COLUMN merge_identity_subject text,
    ADD COLUMN mismatch_reason text CHECK (
        mismatch_reason IS NULL OR mismatch_reason IN (
            'approval_missing',
            'approval_rejected',
            'approval_subject_mismatch',
            'identity_not_active',
            'pull_request_author',
            'merge_identity_conflict',
            'repository_mismatch',
            'pull_request_mismatch',
            'head_changed',
            'pull_request_not_open',
            'draft_not_allowed',
            'required_check_not_successful',
            'provider_rejected',
            'provider_outcome_uncertain'
        )
    ),
    ADD COLUMN provider_receipt text,
    ADD COLUMN submitted_at timestamptz,
    ADD COLUMN reconciled_at timestamptz,
    ADD CONSTRAINT github_merge_executions_status_check CHECK (
        status IN (
            'reserved', 'submitting', 'uncertain', 'reconciling',
            'succeeded', 'failed'
        )
    ),
    ADD CONSTRAINT github_merge_executions_required_checks_array CHECK (
        jsonb_typeof(required_checks) = 'array'
    ),
    ADD CONSTRAINT github_merge_executions_submission_state CHECK (
        status = 'reserved' OR submitted_at IS NOT NULL
    ),
    ADD CONSTRAINT github_merge_executions_receipt_state CHECK (
        provider_receipt IS NULL OR status = 'succeeded'
    );

CREATE UNIQUE INDEX github_merge_executions_provider_receipt_once
    ON github_merge_executions (provider_receipt)
    WHERE provider_receipt IS NOT NULL;

CREATE INDEX github_merge_executions_reconciliation_idx
    ON github_merge_executions (updated_at, id)
    WHERE status IN ('submitting', 'uncertain', 'reconciling');

CREATE FUNCTION reject_github_merge_binding_mutation()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF NEW.run_id IS DISTINCT FROM OLD.run_id
       OR NEW.node_id IS DISTINCT FROM OLD.node_id
       OR NEW.repository IS DISTINCT FROM OLD.repository
       OR NEW.pull_request_number IS DISTINCT FROM OLD.pull_request_number
       OR NEW.expected_head_sha IS DISTINCT FROM OLD.expected_head_sha
       OR NEW.approval_attestation_id IS DISTINCT FROM OLD.approval_attestation_id
       OR NEW.idempotency_key IS DISTINCT FROM OLD.idempotency_key
       OR NEW.required_checks IS DISTINCT FROM OLD.required_checks THEN
        RAISE EXCEPTION 'GitHub merge execution binding is immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER github_merge_execution_binding_immutable
    BEFORE UPDATE ON github_merge_executions
    FOR EACH ROW EXECUTE FUNCTION reject_github_merge_binding_mutation();
