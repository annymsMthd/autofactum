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
END;
$$;
\else
\echo 'Migration 0022 is not applied; ownership checks skipped for pre-migration capture.'
\endif
