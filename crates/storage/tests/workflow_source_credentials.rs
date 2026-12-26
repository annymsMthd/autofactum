use std::borrow::Cow;

use autofactum_storage::{
    GithubAppRole, GithubMergeAppConnectionRecord, GithubWorkflowSourceAppConnectionRecord,
    PgRunRepository, StoreError,
};
use sqlx::{PgPool, migrate::Migrator};
use uuid::Uuid;

static ALL_MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

fn pre_workflow_source_migrator() -> Migrator {
    Migrator {
        migrations: Cow::Owned(
            ALL_MIGRATIONS
                .iter()
                .filter(|migration| migration.version < 23)
                .cloned()
                .collect(),
        ),
        ignore_missing: ALL_MIGRATIONS.ignore_missing,
        locking: ALL_MIGRATIONS.locking,
        no_tx: ALL_MIGRATIONS.no_tx,
    }
}

async fn seed_write_capable_connections(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO github_app_connections
            (singleton, app_id, app_slug, installation_id, repositories, pem_sha256)
         VALUES (true, 101, 'target-app', 201, '[\"example/target\"]', $1)",
    )
    .bind([1_u8; 32].as_slice())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO github_merge_app_connections
            (singleton, app_id, app_slug, installation_id, repositories,
             provider_subject, pem_sha256)
         VALUES (true, 102, 'merge-app', 202, '[\"example/target\"]',
                 'merge-app[bot]', $1)",
    )
    .bind([2_u8; 32].as_slice())
    .execute(pool)
    .await
    .unwrap();
}

async fn write_capable_snapshot(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT to_jsonb(connection)::text
           FROM (
                 SELECT 'target' AS role, app_id, app_slug, installation_id,
                        repositories, pem_sha256
                   FROM github_app_connections
                 UNION ALL
                 SELECT 'merge' AS role, app_id, app_slug, installation_id,
                        repositories, pem_sha256
                   FROM github_merge_app_connections
                ) connection
          ORDER BY role",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrations = false)]
async fn additive_migration_preserves_existing_write_credentials_without_copying(pool: PgPool) {
    pre_workflow_source_migrator().run(&pool).await.unwrap();
    seed_write_capable_connections(&pool).await;
    let before = write_capable_snapshot(&pool).await;

    ALL_MIGRATIONS.run(&pool).await.unwrap();

    assert_eq!(write_capable_snapshot(&pool).await, before);
    let source_connections: i64 =
        sqlx::query_scalar("SELECT count(*) FROM github_workflow_source_app_connections")
            .fetch_one(&pool)
            .await
            .unwrap();
    let source_states: i64 =
        sqlx::query_scalar("SELECT count(*) FROM github_workflow_source_app_setup_states")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((source_connections, source_states), (0, 0));
}

#[sqlx::test(migrations = false)]
async fn workflow_source_migration_rolls_back_atomically(pool: PgPool) {
    pre_workflow_source_migrator().run(&pool).await.unwrap();
    seed_write_capable_connections(&pool).await;
    let before = write_capable_snapshot(&pool).await;

    let mut transaction = pool.begin().await.unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/0023_github_workflow_source_app.sql"
    ))
    .execute(&mut *transaction)
    .await
    .unwrap();
    transaction.rollback().await.unwrap();

    assert_eq!(write_capable_snapshot(&pool).await, before);
    let source_tables_absent: bool = sqlx::query_scalar(
        "SELECT to_regclass('public.github_workflow_source_app_connections') IS NULL
            AND to_regclass('public.github_workflow_source_app_setup_states') IS NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(source_tables_absent);
}

#[sqlx::test(migrations = "./migrations")]
async fn workflow_source_state_and_connection_are_role_and_factory_scoped(pool: PgPool) {
    let repository = PgRunRepository::new(pool.clone());
    let state = [11_u8; 32];

    assert!(matches!(
        repository
            .create_github_workflow_source_setup_state(
                &state,
                "https://factory.invalid",
                GithubAppRole::TargetPublication,
                600,
            )
            .await,
        Err(StoreError::GithubAppRoleMismatch)
    ));
    repository
        .create_github_workflow_source_setup_state(
            &state,
            "https://factory.invalid",
            GithubAppRole::WorkflowSource,
            600,
        )
        .await
        .unwrap();
    assert_eq!(
        repository
            .consume_github_workflow_source_setup_state(&state, GithubAppRole::Merge)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        repository
            .consume_github_workflow_source_setup_state(&state, GithubAppRole::WorkflowSource)
            .await
            .unwrap()
            .as_deref(),
        Some("https://factory.invalid")
    );
    assert_eq!(
        repository
            .consume_github_workflow_source_setup_state(&state, GithubAppRole::WorkflowSource)
            .await
            .unwrap(),
        None
    );

    repository
        .save_github_app_connection(101, "target-app", &[1_u8; 32])
        .await
        .unwrap();
    repository
        .save_github_merge_app_connection(&GithubMergeAppConnectionRecord {
            app_id: 102,
            app_slug: "merge-app".into(),
            installation_id: 202,
            repositories: vec!["example/target".into()],
            provider_subject: "merge-app[bot]".into(),
            pem_sha256: [2_u8; 32],
        })
        .await
        .unwrap();

    for conflicting in [
        GithubWorkflowSourceAppConnectionRecord {
            app_id: 101,
            app_slug: "source-app".into(),
            installation_id: Some(301),
            repositories: vec!["example/workflows".into()],
            pem_sha256: [3_u8; 32],
        },
        GithubWorkflowSourceAppConnectionRecord {
            app_id: 103,
            app_slug: "source-app".into(),
            installation_id: Some(301),
            repositories: vec!["example/workflows".into()],
            pem_sha256: [2_u8; 32],
        },
    ] {
        assert!(
            repository
                .save_github_workflow_source_app_connection(&conflicting)
                .await
                .is_err()
        );
    }

    let initial = GithubWorkflowSourceAppConnectionRecord {
        app_id: 103,
        app_slug: "source-app".into(),
        installation_id: Some(301),
        repositories: vec!["example/workflows".into()],
        pem_sha256: [3_u8; 32],
    };
    repository
        .save_github_workflow_source_app_connection(&initial)
        .await
        .unwrap();
    let loaded = repository
        .load_github_workflow_source_app_connection()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded, initial);

    let rotated = GithubWorkflowSourceAppConnectionRecord {
        repositories: vec!["example/workflows".into(), "example/shared".into()],
        pem_sha256: [4_u8; 32],
        ..initial.clone()
    };
    repository
        .save_github_workflow_source_app_connection(&rotated)
        .await
        .unwrap();
    let reloaded = repository
        .load_github_workflow_source_app_connection()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reloaded, rotated);
    assert_ne!(loaded, reloaded, "cache key equality must observe rotation");

    assert!(
        repository
            .save_github_app_connection(103, "reused-target-app", &[9_u8; 32])
            .await
            .is_err(),
        "the target role must not adopt the source App identity"
    );

    let disabled_factory = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO factories(id, slug, display_name, is_default, enabled)
         VALUES($1, 'disabled-source', 'Disabled source', false, false)",
    )
    .bind(disabled_factory)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO github_workflow_source_app_connections
            (factory_id, app_id, app_slug, installation_id, repositories, pem_sha256)
         VALUES($1, 103, 'foreign-source', 401, '[\"foreign/workflows\"]', $2)",
    )
    .bind(disabled_factory)
    .bind([4_u8; 32].as_slice())
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        repository
            .load_github_workflow_source_app_connection()
            .await
            .unwrap()
            .unwrap(),
        rotated
    );

    repository
        .delete_github_workflow_source_app_connection()
        .await
        .unwrap();
    assert!(
        repository
            .load_github_workflow_source_app_connection()
            .await
            .unwrap()
            .is_none()
    );
}
