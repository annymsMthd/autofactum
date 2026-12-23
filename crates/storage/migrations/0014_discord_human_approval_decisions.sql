-- Expand-only durable bindings for Discord-backed human approval decisions.
-- Existing rows remain readable by the previous application during rollback.

ALTER TABLE human_approval_gates
    ADD COLUMN action_sha256 bytea CHECK (
        action_sha256 IS NULL OR octet_length(action_sha256) = 32
    ),
    ADD COLUMN discord_connection_id text,
    ADD COLUMN discord_guild_id text CHECK (
        discord_guild_id IS NULL OR discord_guild_id ~ '^[0-9]{1,20}$'
    ),
    ADD COLUMN discord_channel_id text CHECK (
        discord_channel_id IS NULL OR discord_channel_id ~ '^[0-9]{1,20}$'
    ),
    ADD COLUMN discord_thread_id text CHECK (
        discord_thread_id IS NULL OR discord_thread_id = ''
        OR discord_thread_id ~ '^[0-9]{1,20}$'
    ),
    ADD COLUMN delivery_id uuid REFERENCES provider_deliveries(id),
    ADD COLUMN reaction_watch_id uuid REFERENCES discord_reaction_watches(id),
    ADD COLUMN rejected_at timestamptz,
    ADD CONSTRAINT human_approval_gates_discord_scope_complete CHECK (
        (discord_connection_id IS NULL AND discord_guild_id IS NULL
            AND discord_channel_id IS NULL AND discord_thread_id IS NULL)
        OR
        (discord_connection_id IS NOT NULL AND discord_guild_id IS NOT NULL
            AND discord_channel_id IS NOT NULL AND discord_thread_id IS NOT NULL)
    ),
    ADD CONSTRAINT human_approval_gates_rejected_state CHECK (
        (status = 'rejected' AND rejected_at IS NOT NULL)
        OR (status <> 'rejected' AND rejected_at IS NULL)
    );

CREATE UNIQUE INDEX human_approval_gates_delivery_once
    ON human_approval_gates (delivery_id)
    WHERE delivery_id IS NOT NULL;

CREATE UNIQUE INDEX human_approval_gates_watch_once
    ON human_approval_gates (reaction_watch_id)
    WHERE reaction_watch_id IS NOT NULL;

ALTER TABLE discord_reaction_watches
    ADD COLUMN gate_run_id uuid,
    ADD COLUMN gate_node_id text,
    ADD COLUMN delivery_id uuid REFERENCES provider_deliveries(id),
    ADD CONSTRAINT discord_reaction_watches_gate_fk
        FOREIGN KEY (gate_run_id, gate_node_id)
        REFERENCES human_approval_gates(run_id, node_id) ON DELETE RESTRICT,
    ADD CONSTRAINT discord_reaction_watches_gate_complete CHECK (
        (gate_run_id IS NULL AND gate_node_id IS NULL AND delivery_id IS NULL)
        OR
        (gate_run_id IS NOT NULL AND gate_node_id IS NOT NULL AND delivery_id IS NOT NULL)
    );

CREATE UNIQUE INDEX discord_reaction_watches_gate_once
    ON discord_reaction_watches (gate_run_id, gate_node_id)
    WHERE gate_run_id IS NOT NULL;

ALTER TABLE approval_attestations
    ADD COLUMN subject jsonb,
    ADD COLUMN action_sha256 bytea CHECK (
        action_sha256 IS NULL OR octet_length(action_sha256) = 32
    ),
    ADD COLUMN source_connection_id text,
    ADD COLUMN source_tenant_id text,
    ADD COLUMN source_message_id text;

CREATE UNIQUE INDEX approval_attestations_gate_once
    ON approval_attestations (run_id, node_id);

CREATE TABLE human_approval_ineligible_identities (
    repository text NOT NULL CHECK (repository <> ''),
    pull_request_number bigint NOT NULL CHECK (pull_request_number > 0),
    human_identity_id uuid NOT NULL REFERENCES human_identities(id),
    reason text NOT NULL CHECK (reason IN (
        'pull_request_author', 'automation_identity', 'merge_identity'
    )),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (repository, pull_request_number, human_identity_id, reason)
);

CREATE INDEX provider_interactions_unconsumed_trusted_discord
    ON provider_interactions (received_at, id)
    WHERE provider = 'discord' AND kind = 'reaction'
      AND trusted = true AND consumed_at IS NULL;

CREATE FUNCTION reject_human_approval_subject_mutation()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF NEW.subject IS DISTINCT FROM OLD.subject
       OR NEW.subject_sha256 IS DISTINCT FROM OLD.subject_sha256
       OR NEW.action_sha256 IS DISTINCT FROM OLD.action_sha256
       OR NEW.policy_version IS DISTINCT FROM OLD.policy_version
       OR NEW.repository IS DISTINCT FROM OLD.repository
       OR NEW.pull_request_number IS DISTINCT FROM OLD.pull_request_number
       OR NEW.expected_head_sha IS DISTINCT FROM OLD.expected_head_sha
       OR NEW.discord_connection_id IS DISTINCT FROM OLD.discord_connection_id
       OR NEW.discord_guild_id IS DISTINCT FROM OLD.discord_guild_id
       OR NEW.discord_channel_id IS DISTINCT FROM OLD.discord_channel_id
       OR NEW.discord_thread_id IS DISTINCT FROM OLD.discord_thread_id THEN
        RAISE EXCEPTION 'human approval gate subject is immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER human_approval_gate_subject_immutable
    BEFORE UPDATE ON human_approval_gates
    FOR EACH ROW EXECUTE FUNCTION reject_human_approval_subject_mutation();
