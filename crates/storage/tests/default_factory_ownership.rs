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
