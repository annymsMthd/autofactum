\set ON_ERROR_STOP on
\pset pager off

-- Emit only sanitized counts and MD5 fingerprints. Raw rows and secret-shaped
-- values are hashed inside PostgreSQL and never printed.
CREATE TEMP TABLE autofactum_reconciliation (
    table_name text PRIMARY KEY,
    row_count bigint NOT NULL,
    stable_rows_md5 text NOT NULL
);

DO $$
DECLARE
    item record;
    rows bigint;
    digest text;
BEGIN
    FOR item IN
        SELECT * FROM (VALUES
            ('approval_attestations', 'id'),
            ('approval_requests', 'id'),
            ('automation_settings', 'singleton'),
            ('blueprint_versions', 'id'),
            ('candidate_evidence_publications', 'run_id'),
            ('candidate_evidence_read_grants', 'token_sha256, run_id, repository'),
            ('candidate_test_intakes', 'run_id, node_id'),
            ('candidate_test_receipts', 'run_id, node_id'),
            ('discord_connection_destinations', 'connection_id, guild_id, channel_id, thread_id'),
            ('discord_connection_lifecycle', 'connection_id'),
            ('discord_connections', 'id'),
            ('discord_reaction_watches', 'id'),
            ('external_work_items', 'id'),
            ('github_app_connections', 'singleton'),
            ('github_app_setup_states', 'state_sha256'),
            ('github_merge_app_candidates', 'singleton'),
            ('github_merge_app_connections', 'singleton'),
            ('github_merge_app_setup_states', 'state_sha256'),
            ('github_merge_executions', 'id'),
            ('human_approval_gates', 'run_id, node_id'),
            ('human_approval_ineligible_identities', 'repository, pull_request_number, human_identity_id, reason'),
            ('human_identities', 'id'),
            ('model_provider_connections', 'provider'),
            ('node_executions', 'run_id, node_id'),
            ('production_line_drafts', 'line_id'),
            ('production_line_versions', 'line_id, version'),
            ('production_lines', 'id'),
            ('provider_deliveries', 'id'),
            ('provider_identity_links', 'provider, provider_subject'),
            ('provider_identity_verifications', 'id'),
            ('provider_interactions', 'id'),
            ('provider_operations', 'id'),
            ('pull_request_approval_gates', 'run_id, node_id'),
            ('run_events', 'run_id, sequence'),
            ('workflow_runs', 'id')
        ) AS inventory(table_name, stable_order)
    LOOP
        EXECUTE format(
            'SELECT count(*), md5(COALESCE(jsonb_agg(to_jsonb(t) - ARRAY[''factory_id'', ''quarantine_reason''] ORDER BY %s)::text, ''[]'')) FROM %I t',
            item.stable_order,
            item.table_name
        ) INTO rows, digest;
        INSERT INTO autofactum_reconciliation VALUES (item.table_name, rows, digest);
    END LOOP;
END;
$$;

SELECT table_name, row_count, stable_rows_md5
FROM autofactum_reconciliation
ORDER BY table_name;

SELECT version, success
FROM _sqlx_migrations
ORDER BY version;

SELECT to_regclass('public.factories') IS NOT NULL AS factory_migration_applied \gset
\if :factory_migration_applied
SELECT id, slug, display_name, is_default, enabled
FROM factories
ORDER BY id;

DO $$
DECLARE
    table_name text;
    violations bigint;
    default_id uuid;
    expected_path_names text[];
    actual_path_names text[];
    path_definition_digest text;
BEGIN
    SELECT id INTO STRICT default_id
      FROM factories
     WHERE slug = 'default' AND is_default AND enabled;

    IF (SELECT count(*) FROM factories WHERE is_default) <> 1
       OR (SELECT count(*) FROM factories WHERE enabled) <> 1 THEN
        RAISE EXCEPTION 'Factory registry has an ambiguous default or enabled scope';
    END IF;

    FOREACH table_name IN ARRAY ARRAY[
        'approval_attestations', 'approval_requests', 'automation_settings',
        'blueprint_versions', 'candidate_evidence_publications',
        'candidate_evidence_read_grants', 'candidate_test_intakes',
        'candidate_test_receipts', 'discord_connection_destinations',
        'discord_connection_lifecycle', 'discord_connections',
        'discord_reaction_watches', 'external_work_items',
        'github_app_connections', 'github_app_setup_states',
        'github_merge_app_candidates', 'github_merge_app_connections',
        'github_merge_app_setup_states', 'github_merge_executions',
        'human_approval_gates', 'human_approval_ineligible_identities',
        'model_provider_connections', 'node_executions',
        'production_line_drafts', 'production_line_versions', 'production_lines',
        'provider_deliveries', 'provider_identity_links',
        'provider_identity_verifications', 'provider_interactions',
        'provider_operations', 'pull_request_approval_gates', 'run_events',
        'workflow_runs'
    ]
    LOOP
        EXECUTE format(
            'SELECT count(*) FROM %I WHERE factory_id IS NULL OR factory_id <> $1',
            table_name
        ) INTO violations USING default_id;
        IF violations <> 0 THEN
            RAISE EXCEPTION '% has % rows outside the enabled default Factory', table_name, violations;
        END IF;
    END LOOP;

    SELECT array_agg(format('af_path_%s', lpad(number::text, 2, '0')) ORDER BY number)
      INTO expected_path_names
      FROM generate_series(1, autofactum_factory_path_constraint_count()) number;

    SELECT array_agg(conname ORDER BY conname)
      INTO actual_path_names
      FROM pg_constraint
     WHERE connamespace = 'public'::regnamespace
       AND conname LIKE 'af_path_%';

    IF actual_path_names IS DISTINCT FROM expected_path_names THEN
        RAISE EXCEPTION 'Factory path constraint set is incomplete: expected %, found %',
            expected_path_names, actual_path_names;
    END IF;

    SELECT count(*) INTO violations
      FROM pg_constraint
     WHERE connamespace = 'public'::regnamespace
       AND conname = ANY(expected_path_names)
       AND NOT convalidated;
    IF violations <> 0 THEN
        RAISE EXCEPTION 'unvalidated Factory path constraints: %', violations;
    END IF;

    SELECT count(*) INTO violations
      FROM pg_constraint
     WHERE connamespace = 'public'::regnamespace
       AND conname LIKE 'af_path_%'
       AND contype = 'f'
       AND confdeltype = 'r'
       AND NOT condeferrable
       AND NOT condeferred;
    IF violations <> 29 THEN
        RAISE EXCEPTION 'Factory path foreign-key definitions are inconsistent: expected 29, found %',
            violations;
    END IF;

    SELECT md5(string_agg(
               conrelid::regclass::text || ':' || conname || ':' || pg_get_constraintdef(oid, true),
               E'\n' ORDER BY conname
           ))
      INTO path_definition_digest
      FROM pg_constraint
     WHERE connamespace = 'public'::regnamespace
       AND conname LIKE 'af_path_%'
       AND contype = 'f';
    IF path_definition_digest <> '5e4c83af15c7bbf48808217e1b3281b9' THEN
        RAISE EXCEPTION 'Factory path foreign-key definition digest is inconsistent';
    END IF;

    SELECT autofactum_factory_path_orphan_count() INTO violations;
    IF violations <> 0 THEN
        RAISE EXCEPTION 'orphaned declarative Factory paths: %', violations;
    END IF;

    SELECT count(*) INTO violations
      FROM (
        VALUES
          ('af_path_26', 'approval_attestations',
           'enforce_discord_lifecycle_factory_path',
           '^CREATE CONSTRAINT TRIGGER af_path_26 AFTER (INSERT OR UPDATE|UPDATE OR INSERT) ON (public\.)?approval_attestations DEFERRABLE INITIALLY IMMEDIATE FOR EACH ROW EXECUTE FUNCTION enforce_discord_lifecycle_factory_path\(\)$'),
          ('af_path_30', 'provider_deliveries',
           'enforce_discord_lifecycle_factory_path',
           '^CREATE CONSTRAINT TRIGGER af_path_30 AFTER (INSERT OR UPDATE|UPDATE OR INSERT) ON (public\.)?provider_deliveries DEFERRABLE INITIALLY IMMEDIATE FOR EACH ROW EXECUTE FUNCTION enforce_discord_lifecycle_factory_path\(\)$'),
          ('af_path_31', 'provider_identity_links',
           'enforce_discord_lifecycle_factory_path',
           '^CREATE CONSTRAINT TRIGGER af_path_31 AFTER (INSERT OR UPDATE|UPDATE OR INSERT) ON (public\.)?provider_identity_links DEFERRABLE INITIALLY IMMEDIATE FOR EACH ROW EXECUTE FUNCTION enforce_discord_lifecycle_factory_path\(\)$'),
          ('af_path_33', 'provider_interactions',
           'enforce_discord_lifecycle_factory_path',
           '^CREATE CONSTRAINT TRIGGER af_path_33 AFTER (INSERT OR UPDATE|UPDATE OR INSERT) ON (public\.)?provider_interactions DEFERRABLE INITIALLY IMMEDIATE FOR EACH ROW EXECUTE FUNCTION enforce_discord_lifecycle_factory_path\(\)$'),
          ('af_path_34', 'discord_connection_lifecycle',
           'enforce_discord_lifecycle_children',
           '^CREATE CONSTRAINT TRIGGER af_path_34 AFTER (DELETE OR UPDATE|UPDATE OR DELETE) OF factory_id, connection_id ON (public\.)?discord_connection_lifecycle DEFERRABLE INITIALLY IMMEDIATE FOR EACH ROW EXECUTE FUNCTION enforce_discord_lifecycle_children\(\)$')
      ) AS expected(trigger_name, table_name, function_name, definition_pattern)
      LEFT JOIN pg_trigger trigger_state
        ON trigger_state.tgname = expected.trigger_name
       AND trigger_state.tgrelid = expected.table_name::regclass
     WHERE trigger_state.oid IS NULL
        OR trigger_state.tgenabled <> 'O'
        OR trigger_state.tgconstraint = 0
        OR trigger_state.tgfoid <> expected.function_name::regproc
        OR pg_get_triggerdef(trigger_state.oid) !~ expected.definition_pattern;
    IF violations <> 0 THEN
        RAISE EXCEPTION 'Factory path trigger definitions or enabled state are inconsistent: %',
            violations;
    END IF;

    SELECT count(*) INTO violations
      FROM (
        SELECT 1
          FROM approval_attestations child
          LEFT JOIN discord_connection_lifecycle lifecycle
            ON lifecycle.factory_id = child.factory_id
           AND lifecycle.connection_id = child.source_connection_id
         WHERE child.source_adapter = 'discord' AND lifecycle.connection_id IS NULL
        UNION ALL
        SELECT 1
          FROM provider_deliveries child
          LEFT JOIN discord_connection_lifecycle lifecycle
            ON lifecycle.factory_id = child.factory_id
           AND lifecycle.connection_id = child.connection_id
         WHERE child.provider = 'discord' AND lifecycle.connection_id IS NULL
        UNION ALL
        SELECT 1
          FROM provider_identity_links child
          LEFT JOIN discord_connection_lifecycle lifecycle
            ON lifecycle.factory_id = child.factory_id
           AND lifecycle.connection_id = child.connection_id
         WHERE child.provider = 'discord' AND lifecycle.connection_id IS NULL
        UNION ALL
        SELECT 1
          FROM provider_interactions child
          LEFT JOIN discord_connection_lifecycle lifecycle
            ON lifecycle.factory_id = child.factory_id
           AND lifecycle.connection_id = child.connection_id
         WHERE child.provider = 'discord' AND lifecycle.connection_id IS NULL
      ) AS orphaned_discord_children;
    IF violations <> 0 THEN
        RAISE EXCEPTION 'orphaned Discord Factory paths: %', violations;
    END IF;
END;
$$;
\else
\echo 'Migration 0022 is not applied; ownership checks skipped for pre-migration capture.'
\endif
