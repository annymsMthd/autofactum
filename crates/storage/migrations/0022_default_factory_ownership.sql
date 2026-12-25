-- Additive ownership boundary for the single-Factory deployment.
-- The stable default permits previous application images to keep inserting rows
-- while migration 0018 is retained during rollback.

CREATE TABLE IF NOT EXISTS factories (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    slug text NOT NULL UNIQUE CHECK (slug <> ''),
    display_name text NOT NULL CHECK (display_name <> ''),
    is_default boolean NOT NULL DEFAULT false,
    enabled boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO factories (slug, display_name, is_default, enabled)
VALUES ('default', 'Default Factory', true, true)
ON CONFLICT (slug) DO NOTHING;

DO $$
BEGIN
    IF (SELECT count(*) FROM factories WHERE slug = 'default' AND is_default AND enabled) <> 1
       OR (SELECT count(*) FROM factories WHERE is_default) <> 1
       OR (SELECT count(*) FROM factories WHERE enabled) <> 1 THEN
        RAISE EXCEPTION 'default Factory registry is inconsistent';
    END IF;
END;
$$;

CREATE UNIQUE INDEX factories_one_default_idx
    ON factories (is_default) WHERE is_default;
CREATE UNIQUE INDEX factories_one_enabled_idx
    ON factories (enabled) WHERE enabled;

CREATE FUNCTION autofactum_default_factory_id()
RETURNS uuid
LANGUAGE sql
STABLE
AS $$
    SELECT id
      FROM factories
     WHERE is_default AND enabled
$$;

-- Immutable history is backfilled only after proving the expected trigger
-- definitions and enabled state. The table locks keep this narrow exception
-- inside the migration transaction; approval deletes remain guarded by their
-- separate trigger throughout.
LOCK TABLE approval_attestations, production_line_versions IN ACCESS EXCLUSIVE MODE;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1
          FROM pg_trigger
         WHERE tgrelid = 'approval_attestations'::regclass
           AND tgname = 'approval_attestations_immutable_update'
           AND tgenabled = 'O'
           AND tgfoid = 'reject_approval_attestation_mutation'::regproc
           AND pg_get_triggerdef(oid) ~
               '^CREATE TRIGGER approval_attestations_immutable_update BEFORE UPDATE ON (public\.)?approval_attestations FOR EACH ROW EXECUTE FUNCTION reject_approval_attestation_mutation\(\)$'
    ) OR NOT EXISTS (
        SELECT 1
          FROM pg_trigger
         WHERE tgrelid = 'approval_attestations'::regclass
           AND tgname = 'approval_attestations_immutable_delete'
           AND tgenabled = 'O'
           AND tgfoid = 'reject_approval_attestation_mutation'::regproc
           AND pg_get_triggerdef(oid) ~
               '^CREATE TRIGGER approval_attestations_immutable_delete BEFORE DELETE ON (public\.)?approval_attestations FOR EACH ROW EXECUTE FUNCTION reject_approval_attestation_mutation\(\)$'
    ) OR NOT EXISTS (
        SELECT 1
          FROM pg_trigger
         WHERE tgrelid = 'production_line_versions'::regclass
           AND tgname = 'production_line_versions_immutable'
           AND tgenabled = 'O'
           AND tgfoid = 'reject_production_line_version_mutation'::regproc
           AND pg_get_triggerdef(oid) ~
               '^CREATE TRIGGER production_line_versions_immutable BEFORE (UPDATE OR DELETE|DELETE OR UPDATE) ON (public\.)?production_line_versions FOR EACH ROW EXECUTE FUNCTION reject_production_line_version_mutation\(\)$'
    ) THEN
        RAISE EXCEPTION 'immutable history trigger state is inconsistent';
    END IF;
END;
$$;

ALTER TABLE approval_attestations
    DISABLE TRIGGER approval_attestations_immutable_update;
ALTER TABLE production_line_versions
    DISABLE TRIGGER production_line_versions_immutable;

ALTER TABLE approval_attestations
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE approval_requests
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE automation_settings
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE blueprint_versions
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE candidate_evidence_publications
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE candidate_evidence_read_grants
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE candidate_test_intakes
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE candidate_test_receipts
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE discord_connection_destinations
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE discord_connection_lifecycle
    DROP CONSTRAINT discord_connection_lifecycle_connection_id_check,
    ADD COLUMN IF NOT EXISTS factory_id uuid DEFAULT autofactum_default_factory_id(),
    ADD COLUMN quarantine_reason text CHECK (
        quarantine_reason IS NULL OR quarantine_reason = 'legacy_identifier_format'
    );

ALTER TABLE discord_connections
    ADD COLUMN IF NOT EXISTS factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE discord_reaction_watches
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE external_work_items
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE github_app_connections
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE github_app_setup_states
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE github_merge_app_candidates
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE github_merge_app_connections
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE github_merge_app_setup_states
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE github_merge_executions
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE human_approval_gates
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE human_approval_ineligible_identities
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE model_provider_connections
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE node_executions
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE production_line_drafts
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE production_line_versions
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE production_lines
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE provider_deliveries
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE provider_identity_links
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE provider_identity_verifications
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE provider_interactions
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE provider_operations
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE pull_request_approval_gates
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE run_events
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

ALTER TABLE workflow_runs
    ADD COLUMN factory_id uuid DEFAULT autofactum_default_factory_id();

UPDATE approval_attestations
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE approval_requests
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE automation_settings
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE blueprint_versions
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE candidate_evidence_publications
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE candidate_evidence_read_grants
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE candidate_test_intakes
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE candidate_test_receipts
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE discord_connection_destinations
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE discord_connection_lifecycle
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE discord_connections
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE discord_reaction_watches
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE external_work_items
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE github_app_connections
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE github_app_setup_states
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE github_merge_app_candidates
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE github_merge_app_connections
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE github_merge_app_setup_states
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE github_merge_executions
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE human_approval_gates
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE human_approval_ineligible_identities
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE model_provider_connections
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE node_executions
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE production_line_drafts
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE production_line_versions
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE production_lines
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE provider_deliveries
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE provider_identity_links
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE provider_identity_verifications
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE provider_interactions
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE provider_operations
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE pull_request_approval_gates
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE run_events
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

UPDATE workflow_runs
SET factory_id = autofactum_default_factory_id()
WHERE factory_id IS NULL;

-- Accepted staged Discord columns must retain the same old-writer default as
-- columns created by this migration. Values are validated below before any
-- registry normalization can hide a foreign owner.
ALTER TABLE discord_connection_lifecycle
    ALTER COLUMN factory_id SET DEFAULT autofactum_default_factory_id();
ALTER TABLE discord_connections
    ALTER COLUMN factory_id SET DEFAULT autofactum_default_factory_id();

-- A copied database can expose a partially staged ownership column from an
-- interrupted/manual rehearsal. Never normalize two owners for one durable
-- Discord connection: stop before the registry upsert can hide the conflict.
DO $$
DECLARE
    conflicting_connections bigint;
BEGIN
    WITH connection_sources(connection_id, factory_id) AS (
        SELECT connection_id, factory_id FROM discord_connection_lifecycle
        UNION ALL SELECT id, factory_id FROM discord_connections
        UNION ALL SELECT approval_connection_id, factory_id FROM automation_settings
            WHERE approval_connection_id IS NOT NULL
        UNION ALL SELECT source_connection_id, factory_id FROM approval_attestations
            WHERE source_connection_id IS NOT NULL AND source_adapter = 'discord'
        UNION ALL SELECT connection_id, factory_id FROM discord_connection_destinations
        UNION ALL SELECT connection_id, factory_id FROM discord_reaction_watches
        UNION ALL SELECT discord_connection_id, factory_id FROM human_approval_gates
            WHERE discord_connection_id IS NOT NULL
        UNION ALL SELECT connection_id, factory_id FROM provider_deliveries
            WHERE provider = 'discord'
        UNION ALL SELECT connection_id, factory_id FROM provider_identity_links
            WHERE connection_id IS NOT NULL AND provider = 'discord'
        UNION ALL SELECT connection_id, factory_id FROM provider_identity_verifications
        UNION ALL SELECT connection_id, factory_id FROM provider_interactions
            WHERE provider = 'discord'
    )
    SELECT count(*) INTO conflicting_connections
      FROM (
          SELECT connection_id
            FROM connection_sources
           GROUP BY connection_id
          HAVING count(DISTINCT factory_id) <> 1
              OR bool_or(factory_id IS DISTINCT FROM autofactum_default_factory_id())
      ) conflicts;

    IF conflicting_connections <> 0 THEN
        RAISE EXCEPTION
            'Discord connection ownership is inconsistent (% connection IDs)',
            conflicting_connections;
    END IF;
END;
$$;

ALTER TABLE approval_attestations
    ENABLE TRIGGER approval_attestations_immutable_update;
ALTER TABLE production_line_versions
    ENABLE TRIGGER production_line_versions_immutable;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_trigger
         WHERE tgrelid = 'approval_attestations'::regclass
           AND tgname = 'approval_attestations_immutable_update' AND tgenabled = 'O'
    ) OR NOT EXISTS (
        SELECT 1 FROM pg_trigger
         WHERE tgrelid = 'approval_attestations'::regclass
           AND tgname = 'approval_attestations_immutable_delete' AND tgenabled = 'O'
    ) OR NOT EXISTS (
        SELECT 1 FROM pg_trigger
         WHERE tgrelid = 'production_line_versions'::regclass
           AND tgname = 'production_line_versions_immutable' AND tgenabled = 'O'
    ) THEN
        RAISE EXCEPTION 'immutable history trigger restoration failed';
    END IF;
END;
$$;

-- Rebuild the durable Discord connection registry from every historical source.
-- Valid credential-backed rows remain operable; malformed or history-only rows
-- are preserved without granting them operational readiness.
WITH connection_sources(connection_id, credential_backed) AS (
    SELECT id, true FROM discord_connections
    UNION ALL SELECT approval_connection_id, false FROM automation_settings
        WHERE approval_connection_id IS NOT NULL
    UNION ALL SELECT source_connection_id, false FROM approval_attestations
        WHERE source_connection_id IS NOT NULL AND source_adapter = 'discord'
    UNION ALL SELECT connection_id, false FROM discord_connection_destinations
    UNION ALL SELECT connection_id, false FROM discord_reaction_watches
    UNION ALL SELECT discord_connection_id, false FROM human_approval_gates
        WHERE discord_connection_id IS NOT NULL
    UNION ALL SELECT connection_id, false FROM provider_deliveries
        WHERE provider = 'discord'
    UNION ALL SELECT connection_id, false FROM provider_identity_links
        WHERE connection_id IS NOT NULL AND provider = 'discord'
    UNION ALL SELECT connection_id, false FROM provider_identity_verifications
    UNION ALL SELECT connection_id, false FROM provider_interactions
        WHERE provider = 'discord'
), classified AS (
    SELECT connection_id,
           bool_or(credential_backed) AS credential_backed,
           connection_id ~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$' AS valid_format
    FROM connection_sources
    GROUP BY connection_id
)
INSERT INTO discord_connection_lifecycle
    (connection_id, status, quarantine_reason, factory_id)
SELECT connection_id,
       CASE WHEN credential_backed AND valid_format THEN 'ready'
            WHEN credential_backed THEN 'invalid'
            ELSE 'disconnected' END,
       CASE WHEN valid_format THEN NULL ELSE 'legacy_identifier_format' END,
       autofactum_default_factory_id()
FROM classified
ON CONFLICT (connection_id) DO UPDATE SET
    status = CASE
        WHEN EXCLUDED.quarantine_reason IS NOT NULL
         AND discord_connection_lifecycle.status IN ('ready', 'rotating')
        THEN 'invalid'
        ELSE discord_connection_lifecycle.status
    END,
    quarantine_reason = COALESCE(
        EXCLUDED.quarantine_reason,
        discord_connection_lifecycle.quarantine_reason
    ),
    factory_id = EXCLUDED.factory_id,
    updated_at = CASE
        WHEN (
            EXCLUDED.quarantine_reason IS NOT NULL
            AND discord_connection_lifecycle.status IN ('ready', 'rotating')
        ) OR discord_connection_lifecycle.quarantine_reason IS DISTINCT FROM
             COALESCE(
                 EXCLUDED.quarantine_reason,
                 discord_connection_lifecycle.quarantine_reason
             )
        THEN now()
        ELSE discord_connection_lifecycle.updated_at
    END;

ALTER TABLE approval_attestations
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_01 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_01 UNIQUE (factory_id, id);

ALTER TABLE approval_requests
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_02 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_02 UNIQUE (factory_id, id);

ALTER TABLE automation_settings
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_03 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_03 UNIQUE (factory_id, singleton);

ALTER TABLE blueprint_versions
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_04 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_04 UNIQUE (factory_id, id);

ALTER TABLE candidate_evidence_publications
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_05 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_05 UNIQUE (factory_id, run_id);

ALTER TABLE candidate_evidence_read_grants
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_06 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_06 UNIQUE (factory_id, token_sha256, run_id, repository);

ALTER TABLE candidate_test_intakes
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_07 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_07 UNIQUE (factory_id, run_id, node_id);

ALTER TABLE candidate_test_receipts
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_08 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_08 UNIQUE (factory_id, run_id, node_id);

ALTER TABLE discord_connection_destinations
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_09 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_09 UNIQUE (factory_id, connection_id, guild_id, channel_id, thread_id);

ALTER TABLE discord_connection_lifecycle
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_10 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_10 UNIQUE (factory_id, connection_id);

ALTER TABLE discord_connections
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_11 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_11 UNIQUE (factory_id, id);

ALTER TABLE discord_reaction_watches
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_12 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_12 UNIQUE (factory_id, id);

ALTER TABLE external_work_items
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_13 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_13 UNIQUE (factory_id, id);

ALTER TABLE github_app_connections
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_14 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_14 UNIQUE (factory_id, singleton);

ALTER TABLE github_app_setup_states
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_15 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_15 UNIQUE (factory_id, state_sha256);

ALTER TABLE github_merge_app_candidates
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_16 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_16 UNIQUE (factory_id, singleton);

ALTER TABLE github_merge_app_connections
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_17 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_17 UNIQUE (factory_id, singleton);

ALTER TABLE github_merge_app_setup_states
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_18 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_18 UNIQUE (factory_id, state_sha256);

ALTER TABLE github_merge_executions
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_19 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_19 UNIQUE (factory_id, id);

ALTER TABLE human_approval_gates
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_20 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_20 UNIQUE (factory_id, run_id, node_id);

ALTER TABLE human_approval_ineligible_identities
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_21 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_21 UNIQUE (factory_id, repository, pull_request_number, human_identity_id, reason);

ALTER TABLE model_provider_connections
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_22 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_22 UNIQUE (factory_id, provider);

ALTER TABLE node_executions
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_23 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_23 UNIQUE (factory_id, run_id, node_id);

ALTER TABLE production_line_drafts
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_24 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_24 UNIQUE (factory_id, line_id);

ALTER TABLE production_line_versions
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_25 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_25 UNIQUE (factory_id, line_id, version);

ALTER TABLE production_lines
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_26 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_26 UNIQUE (factory_id, id);

ALTER TABLE provider_deliveries
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_27 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_27 UNIQUE (factory_id, id);

ALTER TABLE provider_identity_links
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_28 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_28 UNIQUE (factory_id, provider, provider_subject);

ALTER TABLE provider_identity_verifications
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_29 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_29 UNIQUE (factory_id, id);

ALTER TABLE provider_interactions
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_30 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_30 UNIQUE (factory_id, id);

ALTER TABLE provider_operations
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_31 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_31 UNIQUE (factory_id, id);

ALTER TABLE pull_request_approval_gates
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_32 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_32 UNIQUE (factory_id, run_id, node_id);

ALTER TABLE run_events
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_33 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_33 UNIQUE (factory_id, run_id, sequence);

ALTER TABLE workflow_runs
    ALTER COLUMN factory_id SET NOT NULL,
    ADD CONSTRAINT af_owner_34 FOREIGN KEY (factory_id)
        REFERENCES factories(id) ON DELETE RESTRICT,
    ADD CONSTRAINT af_key_34 UNIQUE (factory_id, id);

-- Replace installation-global keys for records whose identity is now Factory-scoped.
-- The composite af_key constraints above remain as the referenced candidate keys.
ALTER TABLE automation_settings DROP CONSTRAINT automation_settings_pkey;
ALTER TABLE model_provider_connections DROP CONSTRAINT model_provider_connections_pkey;
ALTER TABLE discord_connection_destinations
    DROP CONSTRAINT discord_connection_destinations_connection_id_fkey;
ALTER TABLE discord_connections DROP CONSTRAINT discord_connections_pkey;

ALTER TABLE approval_attestations
    ADD CONSTRAINT af_path_01 FOREIGN KEY (factory_id, run_id, node_id)
        REFERENCES human_approval_gates(factory_id, run_id, node_id) ON DELETE RESTRICT;

ALTER TABLE approval_requests
    ADD CONSTRAINT af_path_02 FOREIGN KEY (factory_id, run_id)
        REFERENCES workflow_runs(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE candidate_evidence_publications
    ADD CONSTRAINT af_path_03 FOREIGN KEY (factory_id, run_id, node_id)
        REFERENCES node_executions(factory_id, run_id, node_id) ON DELETE RESTRICT;

ALTER TABLE candidate_evidence_read_grants
    ADD CONSTRAINT af_path_04 FOREIGN KEY (factory_id, run_id)
        REFERENCES workflow_runs(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE candidate_test_intakes
    ADD CONSTRAINT af_path_05 FOREIGN KEY (factory_id, run_id, node_id)
        REFERENCES node_executions(factory_id, run_id, node_id) ON DELETE RESTRICT;

ALTER TABLE candidate_test_receipts
    ADD CONSTRAINT af_path_06 FOREIGN KEY (factory_id, run_id, node_id)
        REFERENCES candidate_test_intakes(factory_id, run_id, node_id) ON DELETE RESTRICT;

ALTER TABLE discord_connections
    ADD CONSTRAINT af_path_07 FOREIGN KEY (factory_id, id)
        REFERENCES discord_connection_lifecycle(factory_id, connection_id) ON DELETE RESTRICT;

ALTER TABLE discord_connection_destinations
    ADD CONSTRAINT af_path_08 FOREIGN KEY (factory_id, connection_id)
        REFERENCES discord_connection_lifecycle(factory_id, connection_id) ON DELETE RESTRICT;

ALTER TABLE discord_reaction_watches
    ADD CONSTRAINT af_path_09 FOREIGN KEY (factory_id, delivery_id)
        REFERENCES provider_deliveries(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE discord_reaction_watches
    ADD CONSTRAINT af_path_10 FOREIGN KEY (factory_id, gate_run_id, gate_node_id)
        REFERENCES human_approval_gates(factory_id, run_id, node_id) ON DELETE RESTRICT;

ALTER TABLE external_work_items
    ADD CONSTRAINT af_path_11 FOREIGN KEY (factory_id, run_id)
        REFERENCES workflow_runs(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE github_merge_executions
    ADD CONSTRAINT af_path_12 FOREIGN KEY (factory_id, approval_attestation_id)
        REFERENCES approval_attestations(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE github_merge_executions
    ADD CONSTRAINT af_path_13 FOREIGN KEY (factory_id, run_id)
        REFERENCES workflow_runs(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE human_approval_gates
    ADD CONSTRAINT af_path_14 FOREIGN KEY (factory_id, delivery_id)
        REFERENCES provider_deliveries(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE human_approval_gates
    ADD CONSTRAINT af_path_15 FOREIGN KEY (factory_id, reaction_watch_id)
        REFERENCES discord_reaction_watches(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE human_approval_gates
    ADD CONSTRAINT af_path_16 FOREIGN KEY (factory_id, run_id, node_id)
        REFERENCES node_executions(factory_id, run_id, node_id) ON DELETE RESTRICT;

ALTER TABLE node_executions
    ADD CONSTRAINT af_path_17 FOREIGN KEY (factory_id, run_id)
        REFERENCES workflow_runs(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE production_line_drafts
    ADD CONSTRAINT af_path_18 FOREIGN KEY (factory_id, line_id)
        REFERENCES production_lines(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE production_line_versions
    ADD CONSTRAINT af_path_19 FOREIGN KEY (factory_id, line_id)
        REFERENCES production_lines(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE provider_deliveries
    ADD CONSTRAINT af_path_20 FOREIGN KEY (factory_id, run_id)
        REFERENCES workflow_runs(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE provider_deliveries
    ADD CONSTRAINT af_path_21 FOREIGN KEY (factory_id, run_id, node_id)
        REFERENCES node_executions(factory_id, run_id, node_id) ON DELETE RESTRICT;

ALTER TABLE provider_operations
    ADD CONSTRAINT af_path_22 FOREIGN KEY (factory_id, run_id)
        REFERENCES workflow_runs(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE pull_request_approval_gates
    ADD CONSTRAINT af_path_23 FOREIGN KEY (factory_id, run_id)
        REFERENCES workflow_runs(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE run_events
    ADD CONSTRAINT af_path_24 FOREIGN KEY (factory_id, run_id)
        REFERENCES workflow_runs(factory_id, id) ON DELETE RESTRICT;

ALTER TABLE workflow_runs
    ADD CONSTRAINT af_path_25 FOREIGN KEY (factory_id, blueprint_version_id)
        REFERENCES blueprint_versions(factory_id, id) ON DELETE RESTRICT;

-- Mixed-provider records can only use a Discord connection from their own Factory.
-- Constraint triggers preserve GitHub rows, whose connection identifiers belong to
-- a different provider registry, while enforcing the same invariant as the
-- declarative composite foreign keys above for every Discord row.
CREATE FUNCTION enforce_discord_lifecycle_factory_path()
RETURNS trigger
LANGUAGE plpgsql
AS $$
DECLARE
    record_json jsonb := to_jsonb(NEW);
    adapter text := COALESCE(record_json ->> 'provider', record_json ->> 'source_adapter');
    connection text := COALESCE(
        record_json ->> 'connection_id',
        record_json ->> 'source_connection_id'
    );
    owner uuid := (record_json ->> 'factory_id')::uuid;
BEGIN
    IF adapter = 'discord' THEN
        IF connection IS NULL THEN
            RAISE foreign_key_violation
                USING MESSAGE = format('%s has no Discord connection', TG_TABLE_NAME);
        END IF;
        PERFORM 1
          FROM discord_connection_lifecycle lifecycle
         WHERE lifecycle.factory_id = owner
           AND lifecycle.connection_id = connection
         FOR KEY SHARE;
        IF NOT FOUND THEN
            RAISE foreign_key_violation
                USING MESSAGE = format(
                    '%s Discord connection is not owned by Factory %s',
                    TG_TABLE_NAME,
                    owner
                );
        END IF;
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION enforce_discord_lifecycle_children()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    -- The lifecycle row is the durable registry key for every Discord child.
    -- PostgreSQL trigger snapshots cannot safely emulate a foreign key when a
    -- repeatable-read transaction deletes the parent after a concurrent child
    -- commits. Registry keys are therefore immutable; disconnect preserves the
    -- row as a tombstone.
    RAISE foreign_key_violation
        USING MESSAGE = format(
            'Discord lifecycle registry key %s in Factory %s is immutable',
            OLD.connection_id,
            OLD.factory_id
        );
END;
$$;

CREATE CONSTRAINT TRIGGER af_path_26
    AFTER INSERT OR UPDATE ON approval_attestations
    DEFERRABLE INITIALLY IMMEDIATE
    FOR EACH ROW EXECUTE FUNCTION enforce_discord_lifecycle_factory_path();

ALTER TABLE automation_settings
    ADD CONSTRAINT af_path_27 FOREIGN KEY (factory_id, approval_connection_id)
        REFERENCES discord_connection_lifecycle(factory_id, connection_id) ON DELETE RESTRICT;
ALTER TABLE discord_reaction_watches
    ADD CONSTRAINT af_path_28 FOREIGN KEY (factory_id, connection_id)
        REFERENCES discord_connection_lifecycle(factory_id, connection_id) ON DELETE RESTRICT;
ALTER TABLE human_approval_gates
    ADD CONSTRAINT af_path_29 FOREIGN KEY (factory_id, discord_connection_id)
        REFERENCES discord_connection_lifecycle(factory_id, connection_id) ON DELETE RESTRICT;
CREATE CONSTRAINT TRIGGER af_path_30
    AFTER INSERT OR UPDATE ON provider_deliveries
    DEFERRABLE INITIALLY IMMEDIATE
    FOR EACH ROW EXECUTE FUNCTION enforce_discord_lifecycle_factory_path();
CREATE CONSTRAINT TRIGGER af_path_31
    AFTER INSERT OR UPDATE ON provider_identity_links
    DEFERRABLE INITIALLY IMMEDIATE
    FOR EACH ROW EXECUTE FUNCTION enforce_discord_lifecycle_factory_path();
ALTER TABLE provider_identity_verifications
    ADD CONSTRAINT af_path_32 FOREIGN KEY (factory_id, connection_id)
        REFERENCES discord_connection_lifecycle(factory_id, connection_id) ON DELETE RESTRICT;
CREATE CONSTRAINT TRIGGER af_path_33
    AFTER INSERT OR UPDATE ON provider_interactions
    DEFERRABLE INITIALLY IMMEDIATE
    FOR EACH ROW EXECUTE FUNCTION enforce_discord_lifecycle_factory_path();

CREATE CONSTRAINT TRIGGER af_path_34
    AFTER DELETE OR UPDATE OF factory_id, connection_id ON discord_connection_lifecycle
    DEFERRABLE INITIALLY IMMEDIATE
    FOR EACH ROW EXECUTE FUNCTION enforce_discord_lifecycle_children();

CREATE FUNCTION autofactum_factory_path_constraint_count()
RETURNS integer
LANGUAGE sql
IMMUTABLE
PARALLEL SAFE
AS $$ SELECT 34 $$;

CREATE FUNCTION autofactum_factory_path_orphan_count()
RETURNS bigint
LANGUAGE plpgsql
STABLE
AS $$
DECLARE
    path record;
    orphaned bigint;
    total bigint := 0;
BEGIN
    FOR path IN
        SELECT constraint_state.conname,
               constraint_state.conrelid::regclass AS child_table,
               constraint_state.confrelid::regclass AS parent_table,
               string_agg(
                   format('child.%I = parent.%I', child_column.attname, parent_column.attname),
                   ' AND ' ORDER BY key_column.ordinality
               ) AS join_clause,
               string_agg(
                   format('child.%I IS NOT NULL', child_column.attname),
                   ' AND ' ORDER BY key_column.ordinality
               ) AS nonnull_clause
          FROM pg_constraint constraint_state
          CROSS JOIN LATERAL unnest(constraint_state.conkey, constraint_state.confkey)
              WITH ORDINALITY AS key_column(child_number, parent_number, ordinality)
          JOIN pg_attribute child_column
            ON child_column.attrelid = constraint_state.conrelid
           AND child_column.attnum = key_column.child_number
          JOIN pg_attribute parent_column
            ON parent_column.attrelid = constraint_state.confrelid
           AND parent_column.attnum = key_column.parent_number
         WHERE constraint_state.connamespace = 'public'::regnamespace
           AND constraint_state.conname LIKE 'af_path_%'
           AND constraint_state.contype = 'f'
         GROUP BY constraint_state.conname, constraint_state.conrelid,
                  constraint_state.confrelid
    LOOP
        EXECUTE format(
            'SELECT count(*) FROM %s child
              WHERE %s
                AND NOT EXISTS (
                    SELECT 1 FROM %s parent WHERE %s
                )',
            path.child_table,
            path.nonnull_clause,
            path.parent_table,
            path.join_clause
        ) INTO orphaned;
        total := total + orphaned;
    END LOOP;
    RETURN total;
END;
$$;

-- Uniqueness that identifies operational records is scoped to a Factory.
ALTER TABLE approval_attestations
    DROP CONSTRAINT approval_attestations_source_adapter_provider_interaction_i_key,
    ADD CONSTRAINT approval_attestations_source_adapter_provider_interaction_i_key
        UNIQUE (factory_id, source_adapter, provider_interaction_id);
ALTER TABLE approval_requests
    DROP CONSTRAINT approval_requests_run_node_unique,
    ADD CONSTRAINT approval_requests_run_node_unique UNIQUE (factory_id, run_id, node_id);
ALTER TABLE blueprint_versions
    DROP CONSTRAINT blueprint_versions_content_sha256_key,
    DROP CONSTRAINT blueprint_versions_name_version_key,
    ADD CONSTRAINT blueprint_versions_content_sha256_key UNIQUE (factory_id, content_sha256),
    ADD CONSTRAINT blueprint_versions_name_version_key UNIQUE (factory_id, name, version);
ALTER TABLE discord_reaction_watches
    DROP CONSTRAINT discord_reaction_watches_connection_id_guild_id_channel_id__key,
    DROP CONSTRAINT discord_reaction_watches_connection_id_provider_message_id_key,
    ADD CONSTRAINT discord_reaction_watches_connection_id_guild_id_channel_id__key
        UNIQUE (factory_id, connection_id, guild_id, channel_id, thread_id, provider_message_id),
    ADD CONSTRAINT discord_reaction_watches_connection_id_provider_message_id_key
        UNIQUE (factory_id, connection_id, provider_message_id);
ALTER TABLE external_work_items
    DROP CONSTRAINT external_work_items_provider_repository_external_id_key,
    ADD CONSTRAINT external_work_items_provider_repository_external_id_key
        UNIQUE (factory_id, provider, repository, external_id);
ALTER TABLE github_merge_executions
    DROP CONSTRAINT github_merge_executions_idempotency_key_key,
    DROP CONSTRAINT github_merge_executions_run_id_node_id_key,
    ADD CONSTRAINT github_merge_executions_idempotency_key_key
        UNIQUE (factory_id, idempotency_key),
    ADD CONSTRAINT github_merge_executions_run_id_node_id_key
        UNIQUE (factory_id, run_id, node_id);
ALTER TABLE production_line_versions
    DROP CONSTRAINT production_line_versions_line_id_draft_revision_key,
    ADD CONSTRAINT production_line_versions_line_id_draft_revision_key
        UNIQUE (factory_id, line_id, draft_revision);
ALTER TABLE provider_deliveries
    DROP CONSTRAINT provider_deliveries_provider_connection_id_provider_message_key,
    DROP CONSTRAINT provider_deliveries_provider_idempotency_key_key,
    ADD CONSTRAINT provider_deliveries_provider_connection_id_provider_message_key
        UNIQUE (factory_id, provider, connection_id, provider_message_id),
    ADD CONSTRAINT provider_deliveries_provider_idempotency_key_key
        UNIQUE (factory_id, provider, idempotency_key);
ALTER TABLE provider_identity_links
    DROP CONSTRAINT provider_identity_links_pkey,
    DROP CONSTRAINT provider_identity_links_provider_human_identity_id_key,
    ADD CONSTRAINT provider_identity_links_pkey
        PRIMARY KEY (factory_id, provider, provider_subject),
    ADD CONSTRAINT provider_identity_links_provider_human_identity_id_key
        UNIQUE (factory_id, provider, human_identity_id);
ALTER TABLE provider_interactions
    DROP CONSTRAINT provider_interactions_provider_connection_id_provider_inter_key,
    ADD CONSTRAINT provider_interactions_provider_connection_id_provider_inter_key
        UNIQUE (factory_id, provider, connection_id, provider_interaction_id);
ALTER TABLE provider_operations
    DROP CONSTRAINT provider_operations_provider_idempotency_key_key,
    ADD CONSTRAINT provider_operations_provider_idempotency_key_key
        UNIQUE (factory_id, provider, idempotency_key);

-- Connection names, installation singletons and OAuth state are unique only
-- inside a Factory. Keep singleton CHECK guards while replacing global keys.
ALTER TABLE discord_connection_lifecycle
    DROP CONSTRAINT discord_connection_lifecycle_pkey,
    ADD CONSTRAINT discord_connection_lifecycle_pkey PRIMARY KEY (factory_id, connection_id);
ALTER TABLE discord_connections
    ADD CONSTRAINT discord_connections_pkey PRIMARY KEY (factory_id, id);
ALTER TABLE github_app_connections
    DROP CONSTRAINT github_app_connections_pkey,
    ADD CONSTRAINT github_app_connections_pkey PRIMARY KEY (factory_id, singleton);
ALTER TABLE github_app_setup_states
    DROP CONSTRAINT github_app_setup_states_pkey,
    ADD CONSTRAINT github_app_setup_states_pkey PRIMARY KEY (factory_id, state_sha256);
ALTER TABLE github_merge_app_connections
    DROP CONSTRAINT github_merge_app_connections_pkey,
    ADD CONSTRAINT github_merge_app_connections_pkey PRIMARY KEY (factory_id, singleton);
ALTER TABLE github_merge_app_setup_states
    DROP CONSTRAINT github_merge_app_setup_states_pkey,
    ADD CONSTRAINT github_merge_app_setup_states_pkey PRIMARY KEY (factory_id, state_sha256);
ALTER TABLE github_merge_app_candidates
    DROP CONSTRAINT github_merge_app_candidates_pkey,
    ADD CONSTRAINT github_merge_app_candidates_pkey PRIMARY KEY (factory_id, singleton);

DROP INDEX approval_attestations_gate_once;
CREATE UNIQUE INDEX approval_attestations_gate_once
    ON approval_attestations (factory_id, run_id, node_id);
DROP INDEX discord_reaction_watches_gate_once;
CREATE UNIQUE INDEX discord_reaction_watches_gate_once
    ON discord_reaction_watches (factory_id, gate_run_id, gate_node_id)
    WHERE gate_run_id IS NOT NULL;
DROP INDEX github_merge_executions_provider_receipt_once;
CREATE UNIQUE INDEX github_merge_executions_provider_receipt_once
    ON github_merge_executions (factory_id, provider_receipt)
    WHERE provider_receipt IS NOT NULL;
DROP INDEX human_approval_gates_delivery_once;
CREATE UNIQUE INDEX human_approval_gates_delivery_once
    ON human_approval_gates (factory_id, delivery_id)
    WHERE delivery_id IS NOT NULL;
DROP INDEX human_approval_gates_watch_once;
CREATE UNIQUE INDEX human_approval_gates_watch_once
    ON human_approval_gates (factory_id, reaction_watch_id)
    WHERE reaction_watch_id IS NOT NULL;
DROP INDEX provider_interactions_discord_reaction_once;
CREATE UNIQUE INDEX provider_interactions_discord_reaction_once
    ON provider_interactions
       (factory_id, connection_id, provider_message_id, emoji, provider_subject)
    WHERE provider = 'discord'
      AND provider_message_id IS NOT NULL
      AND emoji IS NOT NULL;

CREATE INDEX workflow_runs_factory_status_created_at_idx
    ON workflow_runs (factory_id, status, created_at);

CREATE INDEX production_lines_factory_created_at_id_idx
    ON production_lines (factory_id, created_at, id);
