use autofactum_domain::{BlueprintVersionId, RunId, RunStatus};
use autofactum_storage::{NewBlueprintVersion, NewRun, PgRunRepository, StoreError};
use serde_json::json;
use sqlx::{PgPool, Row};
use uuid::Uuid;

#[sqlx::test(migrations = "./migrations")]
async fn clean_install_has_one_immutable_default_factory(pool: PgPool) {
    let rows = sqlx::query("SELECT id, slug, display_name, is_default, enabled FROM factories")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<String, _>("slug"), "default");
    assert_eq!(rows[0].get::<String, _>("display_name"), "Default Factory");
    assert!(rows[0].get::<bool, _>("is_default"));
    assert!(rows[0].get::<bool, _>("enabled"));

    let second = sqlx::query(
        "INSERT INTO factories(id, slug, display_name, is_default, enabled)
         VALUES($1, 'second', 'Second Factory', false, true)",
    )
    .bind(Uuid::now_v7())
    .execute(&pool)
    .await;
    assert!(second.is_err());

    sqlx::query(
        "INSERT INTO factories(id, slug, display_name, is_default, enabled)
         VALUES($1, 'disabled-fixture', 'Disabled Fixture', false, false)",
    )
    .bind(Uuid::now_v7())
    .execute(&pool)
    .await
    .unwrap();
    let duplicate_default = sqlx::query(
        "INSERT INTO factories(id, slug, display_name, is_default, enabled)
         VALUES($1, 'duplicate-default', 'Duplicate Default', true, false)",
    )
    .bind(Uuid::now_v7())
    .execute(&pool)
    .await;
    assert!(duplicate_default.is_err());

    let routed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM factories WHERE is_default AND enabled")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(routed, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn previous_application_inserts_receive_default_ownership(pool: PgPool) {
    let blueprint_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO blueprint_versions
            (id, name, version, definition, content_sha256)
         VALUES($1, 'legacy', 'one', '{}'::jsonb, $2)",
    )
    .bind(blueprint_id)
    .bind([1_u8; 32].as_slice())
    .execute(&pool)
    .await
    .unwrap();

    let run_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO workflow_runs
            (id, blueprint_version_id, status, input, input_sha256, revision)
         VALUES($1, $2, 'pending', '{}'::jsonb, $3, 1)",
    )
    .bind(run_id)
    .bind(blueprint_id)
    .bind([2_u8; 32].as_slice())
    .execute(&pool)
    .await
    .unwrap();

    let blueprint_factory: Uuid =
        sqlx::query_scalar("SELECT factory_id FROM blueprint_versions WHERE id=$1")
            .bind(blueprint_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let run_factory: Uuid = sqlx::query_scalar("SELECT factory_id FROM workflow_runs WHERE id=$1")
        .bind(run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let default_factory: Uuid = sqlx::query_scalar("SELECT autofactum_default_factory_id()")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(blueprint_factory, default_factory);
    assert_eq!(run_factory, blueprint_factory);
}

#[sqlx::test(migrations = "./migrations")]
async fn ownerless_and_unknown_owner_writes_are_rejected(pool: PgPool) {
    let blueprint_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO blueprint_versions
            (id, name, version, definition, content_sha256)
         VALUES($1, 'owned', 'one', '{}'::jsonb, $2)",
    )
    .bind(blueprint_id)
    .bind([3_u8; 32].as_slice())
    .execute(&pool)
    .await
    .unwrap();

    let ownerless = sqlx::query("UPDATE blueprint_versions SET factory_id=NULL WHERE id=$1")
        .bind(blueprint_id)
        .execute(&pool)
        .await;
    assert!(ownerless.is_err());

    let unknown = sqlx::query("UPDATE blueprint_versions SET factory_id=$1 WHERE id=$2")
        .bind(Uuid::now_v7())
        .bind(blueprint_id)
        .execute(&pool)
        .await;
    assert!(unknown.is_err());

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM blueprint_versions WHERE id=$1")
        .bind(blueprint_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn production_line_children_inherit_owner_without_history_mutation(pool: PgPool) {
    let line_id = Uuid::now_v7();
    sqlx::query("INSERT INTO production_lines(id) VALUES($1)")
        .bind(line_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO production_line_drafts(line_id, revision, definition)
         VALUES($1, 1, '{}'::jsonb)",
    )
    .bind(line_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO production_line_versions
            (line_id, version, draft_revision, definition, content_sha256)
         VALUES($1, 1, 1, '{}'::jsonb, $2)",
    )
    .bind(line_id)
    .bind([4_u8; 32].as_slice())
    .execute(&pool)
    .await
    .unwrap();

    let factory: Uuid = sqlx::query_scalar("SELECT factory_id FROM production_lines WHERE id=$1")
        .bind(line_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let default_factory: Uuid = sqlx::query_scalar("SELECT autofactum_default_factory_id()")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(factory, default_factory);

    let update = sqlx::query(
        r#"UPDATE production_line_versions SET definition='{"changed":true}'::jsonb
         WHERE line_id=$1 AND version=1"#,
    )
    .bind(line_id)
    .execute(&pool)
    .await;
    assert!(update.is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn ownership_manifest_classifies_every_application_table_once(pool: PgPool) {
    use std::collections::BTreeSet;

    let manifest: serde_json::Value =
        serde_json::from_str(include_str!("../factory-ownership-manifest.json")).unwrap();
    assert_eq!(
        manifest["migrationMetadata"],
        serde_json::json!(["_sqlx_migrations"])
    );
    let path_constraint_count = manifest["pathConstraintCount"].as_i64().unwrap();
    let declared_path_constraint_count: i32 =
        sqlx::query_scalar("SELECT autofactum_factory_path_constraint_count()")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        i64::from(declared_path_constraint_count),
        path_constraint_count
    );
    let actual_path_constraints: Vec<String> = sqlx::query_scalar(
        "SELECT conname FROM pg_constraint
         WHERE connamespace = 'public'::regnamespace AND conname LIKE 'af_path_%'
         ORDER BY conname",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let expected_path_constraints: Vec<String> = (1..=path_constraint_count)
        .map(|number| format!("af_path_{number:02}"))
        .collect();
    assert_eq!(
        actual_path_constraints, expected_path_constraints,
        "Factory path constraint set must be complete and contiguous"
    );

    let entries = manifest["tables"].as_array().unwrap();
    let names: Vec<&str> = entries
        .iter()
        .map(|entry| {
            assert!(matches!(
                entry["class"].as_str().unwrap(),
                "installation-wide"
                    | "factory-root"
                    | "line-descendant"
                    | "discord-descendant"
                    | "run-descendant"
            ));
            assert!(!entry["owner"].as_str().unwrap().is_empty());
            entry["name"].as_str().unwrap()
        })
        .collect();
    let unique: BTreeSet<&str> = names.iter().copied().collect();
    assert_eq!(
        unique.len(),
        names.len(),
        "manifest contains duplicate tables"
    );

    let actual: BTreeSet<String> = sqlx::query_scalar(
        "SELECT table_name
           FROM information_schema.tables
          WHERE table_schema = 'public'
            AND table_type = 'BASE TABLE'
            AND table_name <> '_sqlx_migrations'",
    )
    .fetch_all(&pool)
    .await
    .unwrap()
    .into_iter()
    .collect();
    let expected: BTreeSet<String> = unique.into_iter().map(str::to_owned).collect();
    assert_eq!(
        expected, actual,
        "ownership manifest must cover the live schema exactly"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn cross_factory_root_and_descendant_writes_are_rejected(pool: PgPool) {
    let default_factory: Uuid = sqlx::query_scalar("SELECT autofactum_default_factory_id()")
        .fetch_one(&pool)
        .await
        .unwrap();
    let disabled_factory = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO factories(id, slug, display_name, is_default, enabled)
         VALUES($1, 'disabled-cross-check', 'Disabled Cross Check', false, false)",
    )
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();

    let default_blueprint = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO blueprint_versions
            (id, name, version, definition, content_sha256, factory_id)
         VALUES($1, 'default-blueprint', 'one', '{}'::jsonb, $2, $3)",
    )
    .bind(default_blueprint)
    .bind([11_u8; 32].as_slice())
    .bind(default_factory)
    .execute(&pool)
    .await
    .unwrap();

    let cross_run = sqlx::query(
        "INSERT INTO workflow_runs
            (id, blueprint_version_id, status, input, input_sha256, revision, factory_id)
         VALUES($1, $2, 'pending', '{}'::jsonb, $3, 0, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(default_blueprint)
    .bind([12_u8; 32].as_slice())
    .bind(disabled_factory)
    .execute(&pool)
    .await;
    assert!(cross_run.is_err());

    let disabled_blueprint = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO blueprint_versions
            (id, name, version, definition, content_sha256, factory_id)
         VALUES($1, 'disabled-blueprint', 'one', '{}'::jsonb, $2, $3)",
    )
    .bind(disabled_blueprint)
    .bind([13_u8; 32].as_slice())
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();
    let disabled_run = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO workflow_runs
            (id, blueprint_version_id, status, input, input_sha256, revision, factory_id)
         VALUES($1, $2, 'pending', '{}'::jsonb, $3, 0, $4)",
    )
    .bind(disabled_run)
    .bind(disabled_blueprint)
    .bind([14_u8; 32].as_slice())
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();

    let cross_event = sqlx::query(
        "INSERT INTO run_events(run_id, sequence, kind, payload, factory_id)
         VALUES($1, 1, 'test', '{}'::jsonb, $2)",
    )
    .bind(disabled_run)
    .bind(default_factory)
    .execute(&pool)
    .await;
    assert!(cross_event.is_err());

    sqlx::query(
        "INSERT INTO discord_connection_lifecycle(connection_id,status,factory_id)
         VALUES('shared-connection','ready',$1)",
    )
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();
    let conflicting_connection = sqlx::query(
        "INSERT INTO discord_connections
            (id,application_id,public_key,bot_token_sha256,factory_id)
         VALUES('shared-connection','42',$1,$2,$3)",
    )
    .bind([15_u8; 32].as_slice())
    .bind([16_u8; 32].as_slice())
    .bind(default_factory)
    .execute(&pool)
    .await;
    assert!(conflicting_connection.is_err());

    sqlx::query(
        "INSERT INTO discord_connection_lifecycle(connection_id,status,factory_id)
         VALUES('default-only','ready',$1)",
    )
    .bind(default_factory)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO node_executions(run_id,node_id,status,factory_id)
         VALUES($1,'approval','pending',$2)",
    )
    .bind(disabled_run)
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();
    let human_identity_id = Uuid::now_v7();
    sqlx::query("INSERT INTO human_identities(id,display_name) VALUES($1,'Factory Tester')")
        .bind(human_identity_id)
        .execute(&pool)
        .await
        .unwrap();

    let cross_delivery = sqlx::query(
        "INSERT INTO provider_deliveries
            (id,run_id,node_id,provider,connection_id,idempotency_key,destination,
             request_sha256,status,factory_id)
         VALUES($1,$2,'approval','discord','default-only','cross-delivery','{}',$3,
                'reserved',$4)",
    )
    .bind(Uuid::now_v7())
    .bind(disabled_run)
    .bind([17_u8; 32].as_slice())
    .bind(disabled_factory)
    .execute(&pool)
    .await;
    assert!(cross_delivery.is_err());

    let cross_identity = sqlx::query(
        "INSERT INTO provider_identity_links
            (provider,provider_subject,human_identity_id,connection_id,lifecycle_state,factory_id)
         VALUES('discord','123',$1,'default-only','verification_required',$2)",
    )
    .bind(human_identity_id)
    .bind(disabled_factory)
    .execute(&pool)
    .await;
    assert!(cross_identity.is_err());

    let cross_interaction = sqlx::query(
        "INSERT INTO provider_interactions
            (id,provider,connection_id,provider_interaction_id,provider_subject,kind,
             trusted,factory_id)
         VALUES($1,'discord','default-only','cross-interaction','123','reaction',false,$2)",
    )
    .bind(Uuid::now_v7())
    .bind(disabled_factory)
    .execute(&pool)
    .await;
    assert!(cross_interaction.is_err());

    sqlx::query(
        "INSERT INTO human_approval_gates
            (run_id,node_id,contract_version,policy_version,subject,subject_sha256,status,
             factory_id)
         VALUES($1,'approval','v1','test/v1','{}',$2,'waiting',$3)",
    )
    .bind(disabled_run)
    .bind([18_u8; 32].as_slice())
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();
    let cross_attestation = sqlx::query(
        "INSERT INTO approval_attestations
            (id,run_id,node_id,subject_sha256,policy_version,human_identity_id,
             source_adapter,provider_subject,provider_interaction_id,decision,decided_at,
             source_connection_id,factory_id)
         VALUES($1,$2,'approval',$3,'test/v1',$4,'discord','123','cross-attestation',
                'approve',now(),'default-only',$5)",
    )
    .bind(Uuid::now_v7())
    .bind(disabled_run)
    .bind([18_u8; 32].as_slice())
    .bind(human_identity_id)
    .bind(disabled_factory)
    .execute(&pool)
    .await;
    assert!(cross_attestation.is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn discord_lifecycle_registry_keys_are_immutable_across_stale_snapshots(pool: PgPool) {
    let factory_id: Uuid = sqlx::query_scalar("SELECT autofactum_default_factory_id()")
        .fetch_one(&pool)
        .await
        .unwrap();
    let identity_id = Uuid::now_v7();
    sqlx::query("INSERT INTO human_identities(id, display_name) VALUES($1, 'Parent Guard')")
        .bind(identity_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO discord_connection_lifecycle(connection_id, status, factory_id)
         VALUES('parent-guard', 'ready', $1)",
    )
    .bind(factory_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO provider_identity_links
            (provider, provider_subject, human_identity_id, connection_id,
             lifecycle_state, factory_id)
         VALUES('discord', 'parent-guard-subject', $1, 'parent-guard',
                'verification_required', $2)",
    )
    .bind(identity_id)
    .bind(factory_id)
    .execute(&pool)
    .await
    .unwrap();

    assert!(
        sqlx::query(
            "DELETE FROM discord_connection_lifecycle
             WHERE factory_id=$1 AND connection_id='parent-guard'",
        )
        .bind(factory_id)
        .execute(&pool)
        .await
        .is_err()
    );
    assert!(
        sqlx::query(
            "UPDATE discord_connection_lifecycle SET connection_id='rekeyed'
             WHERE factory_id=$1 AND connection_id='parent-guard'",
        )
        .bind(factory_id)
        .execute(&pool)
        .await
        .is_err()
    );

    sqlx::query(
        "INSERT INTO discord_connection_lifecycle(connection_id, status, factory_id)
         VALUES('stale-parent', 'ready', $1)",
    )
    .bind(factory_id)
    .execute(&pool)
    .await
    .unwrap();
    let concurrent_identity = Uuid::now_v7();
    sqlx::query("INSERT INTO human_identities(id, display_name) VALUES($1, 'Concurrent Guard')")
        .bind(concurrent_identity)
        .execute(&pool)
        .await
        .unwrap();

    let mut stale_snapshot = pool.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *stale_snapshot)
        .await
        .unwrap();
    sqlx::query_scalar::<_, i64>("SELECT count(*) FROM provider_identity_links")
        .fetch_one(&mut *stale_snapshot)
        .await
        .unwrap();

    sqlx::query(
        "INSERT INTO provider_identity_links
            (provider, provider_subject, human_identity_id, connection_id,
             lifecycle_state, factory_id)
         VALUES('discord', 'stale-parent-subject', $1, 'stale-parent',
                'verification_required', $2)",
    )
    .bind(concurrent_identity)
    .bind(factory_id)
    .execute(&pool)
    .await
    .unwrap();

    assert!(
        sqlx::query(
            "DELETE FROM discord_connection_lifecycle
             WHERE factory_id=$1 AND connection_id='stale-parent'",
        )
        .bind(factory_id)
        .execute(&mut *stale_snapshot)
        .await
        .is_err(),
        "registry-key immutability must not depend on a transaction snapshot"
    );
    stale_snapshot.rollback().await.unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn reconciliation_counts_declarative_orphans_after_triggers_are_reenabled(pool: PgPool) {
    let mut database = pool.acquire().await.unwrap();
    let factory_id: Uuid = sqlx::query_scalar("SELECT autofactum_default_factory_id()")
        .fetch_one(&mut *database)
        .await
        .unwrap();
    let clean: i64 = sqlx::query_scalar("SELECT autofactum_factory_path_orphan_count()")
        .fetch_one(&mut *database)
        .await
        .unwrap();
    assert_eq!(clean, 0);

    sqlx::query("SET session_replication_role = replica")
        .execute(&mut *database)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO discord_connections
            (id, application_id, public_key, bot_token_sha256, factory_id)
         VALUES('orphaned-connection', '1', $1, $2, $3)",
    )
    .bind([1_u8; 32].as_slice())
    .bind([2_u8; 32].as_slice())
    .bind(factory_id)
    .execute(&mut *database)
    .await
    .unwrap();
    sqlx::query("SET session_replication_role = origin")
        .execute(&mut *database)
        .await
        .unwrap();

    let orphaned: i64 = sqlx::query_scalar("SELECT autofactum_factory_path_orphan_count()")
        .fetch_one(&mut *database)
        .await
        .unwrap();
    assert_eq!(orphaned, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn service_schema_verification_accepts_exact_set_and_refuses_pending(pool: PgPool) {
    autofactum_storage::verify_schema(&pool).await.unwrap();

    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 22")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        autofactum_storage::verify_schema(&pool).await,
        Err(autofactum_storage::SchemaVerificationError::MigrationSetMismatch)
    ));
}

#[sqlx::test(migrations = "./migrations")]
async fn service_schema_verification_refuses_checksum_drift(pool: PgPool) {
    sqlx::query("UPDATE _sqlx_migrations SET checksum = $1 WHERE version = 22")
        .bind([0_u8; 32].as_slice())
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        autofactum_storage::verify_schema(&pool).await,
        Err(autofactum_storage::SchemaVerificationError::MigrationMismatch { version: 22 })
    ));
}

#[sqlx::test(migrations = "./migrations")]
async fn operational_uniqueness_is_factory_scoped_for_disabled_fixtures(pool: PgPool) {
    let default_factory: Uuid = sqlx::query_scalar("SELECT autofactum_default_factory_id()")
        .fetch_one(&pool)
        .await
        .unwrap();
    let disabled_factory = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO factories(id, slug, display_name, is_default, enabled)
         VALUES($1, 'disabled-uniqueness', 'Disabled Uniqueness', false, false)",
    )
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();

    for (id, factory_id) in [
        (Uuid::now_v7(), default_factory),
        (Uuid::now_v7(), disabled_factory),
    ] {
        sqlx::query(
            "INSERT INTO blueprint_versions
                (id, name, version, definition, content_sha256, factory_id)
             VALUES($1, 'shared-name', 'one', '{}'::jsonb, $2, $3)",
        )
        .bind(id)
        .bind([21_u8; 32].as_slice())
        .bind(factory_id)
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO automation_settings
                (singleton, target_repository, workflow_repository, workflow_path,
                 workflow_ref, factory_id)
             VALUES(true, 'shared/repository', 'shared/workflow', 'factory.yaml', 'main', $1)",
        )
        .bind(factory_id)
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO model_provider_connections
                (provider, base_url, selected_model, secret_sha256, factory_id)
             VALUES('fixture', 'https://fixture.invalid', 'fixture-model', $1, $2)",
        )
        .bind([22_u8; 32].as_slice())
        .bind(factory_id)
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO discord_connection_lifecycle
                (connection_id, status, factory_id)
             VALUES('shared-discord', 'ready', $1)",
        )
        .bind(factory_id)
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO discord_connections
                (id, application_id, public_key, bot_token_sha256, factory_id)
             VALUES('shared-discord', '123', $1, $2, $3)",
        )
        .bind([23_u8; 32].as_slice())
        .bind([24_u8; 32].as_slice())
        .bind(factory_id)
        .execute(&pool)
        .await
        .unwrap();
    }

    sqlx::query(
        "UPDATE automation_settings SET target_repository = 'hidden/repository'
         WHERE factory_id = $1",
    )
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE model_provider_connections SET base_url = 'https://hidden.invalid'
         WHERE factory_id = $1",
    )
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();

    let repository = PgRunRepository::new(pool.clone());
    let settings = repository
        .load_automation_settings()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(settings.target_repository, "shared/repository");
    let provider = repository
        .load_model_provider_connection("fixture")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(provider.base_url, "https://fixture.invalid");
    repository
        .delete_model_provider_connection("fixture")
        .await
        .unwrap();
    let hidden_provider_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM model_provider_connections WHERE factory_id = $1")
            .bind(disabled_factory)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(hidden_provider_count, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn enabled_default_factory_resolution_is_typed_and_fail_closed(pool: PgPool) {
    let resolved = autofactum_storage::resolve_enabled_default_factory(&pool)
        .await
        .unwrap();
    let stored: Uuid = sqlx::query_scalar("SELECT id FROM factories WHERE slug = 'default'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(resolved.into_uuid(), stored);

    sqlx::query("UPDATE factories SET enabled = false WHERE id = $1")
        .bind(stored)
        .execute(&pool)
        .await
        .unwrap();
    let foreign_live = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO factories(id, slug, display_name, is_default, enabled)
         VALUES($1, 'foreign-live', 'Foreign Live', false, true)",
    )
    .bind(foreign_live)
    .execute(&pool)
    .await
    .unwrap();

    assert!(matches!(
        autofactum_storage::resolve_enabled_default_factory(&pool).await,
        Err(autofactum_storage::StoreError::FactoryScopeUnavailable)
    ));
}

#[sqlx::test(migrations = "./migrations")]
async fn default_bound_repository_hides_disabled_factory_roots(pool: PgPool) {
    let repository = PgRunRepository::new(pool.clone());
    let default_blueprint = NewBlueprintVersion {
        id: BlueprintVersionId::new(),
        name: "visible".into(),
        version: "one".into(),
        definition: json!({}),
        content_sha256: [31_u8; 32],
    };
    repository
        .insert_blueprint_version(&default_blueprint)
        .await
        .unwrap();
    let default_run = NewRun {
        id: RunId::new(),
        blueprint_version_id: default_blueprint.id,
        input: json!({}),
        input_sha256: [32_u8; 32],
    };
    repository.create_run(&default_run).await.unwrap();

    let disabled_factory = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO factories(id, slug, display_name, is_default, enabled)
         VALUES($1, 'disabled-hidden', 'Disabled Hidden', false, false)",
    )
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();
    let hidden_blueprint = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO blueprint_versions
            (id, name, version, definition, content_sha256, factory_id)
         VALUES($1, 'hidden', 'one', '{}'::jsonb, $2, $3)",
    )
    .bind(hidden_blueprint)
    .bind([33_u8; 32].as_slice())
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();
    let hidden_run = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO workflow_runs
            (id, blueprint_version_id, status, input, input_sha256, revision, factory_id)
         VALUES($1, $2, 'pending', '{}'::jsonb, $3, 1, $4)",
    )
    .bind(hidden_run)
    .bind(hidden_blueprint)
    .bind([34_u8; 32].as_slice())
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();

    let active = repository.list_active_runs(100).await.unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, default_run.id);
    assert!(matches!(
        repository.load_run(RunId::from_uuid(hidden_run)).await,
        Err(StoreError::RunNotFound(_))
    ));
    assert!(matches!(
        repository
            .load_blueprint_version(BlueprintVersionId::from_uuid(hidden_blueprint))
            .await,
        Err(StoreError::Database(sqlx::Error::RowNotFound))
    ));

    sqlx::query(
        "INSERT INTO node_executions(run_id, node_id, status, factory_id)
         VALUES($1, 'hidden-node', 'pending', $2)",
    )
    .bind(hidden_run)
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO run_events(run_id, sequence, kind, payload, factory_id)
         VALUES($1, 1, 'hidden.created', '{}'::jsonb, $2)",
    )
    .bind(hidden_run)
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();

    let hidden_run_id = RunId::from_uuid(hidden_run);
    assert!(
        repository
            .load_node_executions(hidden_run_id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        repository
            .load_events(hidden_run_id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        repository
            .transition_run(
                hidden_run_id,
                1,
                RunStatus::Pending,
                RunStatus::Running,
                "hidden.started",
                &json!({}),
            )
            .await,
        Err(StoreError::RunNotFound(_))
    ));
    let hidden_status: String =
        sqlx::query_scalar("SELECT status FROM workflow_runs WHERE id = $1")
            .bind(hidden_run)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(hidden_status, "pending");
}

#[sqlx::test(migrations = "./migrations")]
async fn github_configuration_state_is_factory_scoped(pool: PgPool) {
    let default_factory: Uuid = sqlx::query_scalar("SELECT autofactum_default_factory_id()")
        .fetch_one(&pool)
        .await
        .unwrap();
    let disabled_factory = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO factories(id, slug, display_name, is_default, enabled)
         VALUES($1, 'disabled-github', 'Disabled GitHub', false, false)",
    )
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();

    let setup = [31_u8; 32];
    let pem = [32_u8; 32];
    sqlx::query(
        "INSERT INTO github_app_setup_states
            (state_sha256, origin, expires_at, factory_id)
         VALUES($1, 'foreign', now() + interval '1 hour', $2)",
    )
    .bind(setup.as_slice())
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO github_app_connections
            (singleton, app_id, app_slug, repositories, pem_sha256, factory_id)
         VALUES(true, 991, 'foreign-app', '[]'::jsonb, $1, $2)",
    )
    .bind(pem.as_slice())
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO github_merge_app_setup_states
            (state_sha256, origin, expires_at, factory_id)
         VALUES($1, 'foreign-merge', now() + interval '1 hour', $2)",
    )
    .bind(setup.as_slice())
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO github_merge_app_candidates
            (singleton, app_id, app_slug, pem_sha256, secret_suffix, expires_at, factory_id)
         VALUES(true, 992, 'foreign-candidate', $1,
                'foreign-secret-suffix', now() + interval '1 hour', $2)",
    )
    .bind(pem.as_slice())
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO github_merge_app_connections
            (singleton, app_id, app_slug, installation_id, repositories,
             provider_subject, pem_sha256, factory_id)
         VALUES(true, 993, 'foreign-merge-app', 994, '[]'::jsonb,
                'foreign-subject', $1, $2)",
    )
    .bind(pem.as_slice())
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();

    let repository = PgRunRepository::new(pool.clone());
    repository
        .create_github_setup_state(&setup, "default", 3600)
        .await
        .unwrap();
    repository
        .save_github_app_connection(101, "default-app", &pem)
        .await
        .unwrap();
    repository
        .create_github_merge_setup_state(&setup, "default-merge", 3600)
        .await
        .unwrap();
    repository
        .save_github_merge_app_candidate(
            &autofactum_storage::GithubMergeAppCandidateRecord {
                app_id: 102,
                app_slug: "default-candidate".into(),
                installation_id: None,
                pem_sha256: pem,
                secret_suffix: "default-secret-suffix".into(),
            },
            3600,
        )
        .await
        .unwrap();
    repository
        .save_github_merge_app_connection(&autofactum_storage::GithubMergeAppConnectionRecord {
            app_id: 103,
            app_slug: "default-merge-app".into(),
            installation_id: 104,
            repositories: vec!["annymsMthd/autofactum".into()],
            provider_subject: "default-subject".into(),
            pem_sha256: pem,
        })
        .await
        .unwrap();

    let scoped_counts: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
           (SELECT count(*) FROM github_app_setup_states WHERE state_sha256=$1),
           (SELECT count(*) FROM github_app_connections WHERE singleton),
           (SELECT count(*) FROM github_merge_app_setup_states WHERE state_sha256=$1),
           (SELECT count(*) FROM github_merge_app_candidates WHERE singleton),
           (SELECT count(*) FROM github_merge_app_connections WHERE singleton)",
    )
    .bind(setup.as_slice())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(scoped_counts, (2, 2, 2, 2, 2));
    assert_eq!(
        repository
            .load_github_app_connection()
            .await
            .unwrap()
            .unwrap()
            .app_id,
        101
    );
    let foreign_app: i64 = sqlx::query_scalar(
        "SELECT app_id FROM github_app_connections WHERE factory_id=$1 AND singleton",
    )
    .bind(disabled_factory)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(foreign_app, 991);

    repository.delete_github_app_connection().await.unwrap();
    repository
        .delete_github_merge_app_candidate()
        .await
        .unwrap();
    repository
        .delete_github_merge_app_connection()
        .await
        .unwrap();
    let foreign_rows: i64 = sqlx::query_scalar(
        "SELECT
           (SELECT count(*) FROM github_app_connections WHERE factory_id=$1) +
           (SELECT count(*) FROM github_merge_app_candidates WHERE factory_id=$1) +
           (SELECT count(*) FROM github_merge_app_connections WHERE factory_id=$1)",
    )
    .bind(disabled_factory)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(foreign_rows, 3);
    assert_eq!(
        sqlx::query_scalar::<_, Uuid>("SELECT autofactum_default_factory_id()")
            .fetch_one(&pool)
            .await
            .unwrap(),
        default_factory
    );
}
