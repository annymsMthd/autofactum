use std::borrow::Cow;

use sqlx::{PgPool, Row, migrate::Migrator};
use uuid::Uuid;

static ALL_MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

fn pre_ownership_migrator() -> Migrator {
    Migrator {
        migrations: Cow::Owned(
            ALL_MIGRATIONS
                .iter()
                .filter(|migration| migration.version < 22)
                .cloned()
                .collect(),
        ),
        ignore_missing: ALL_MIGRATIONS.ignore_missing,
        locking: ALL_MIGRATIONS.locking,
        no_tx: ALL_MIGRATIONS.no_tx,
    }
}

async fn assert_ownership_migration_rolled_back(pool: &PgPool) {
    let version: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(version, 21);
    let factories_absent: bool =
        sqlx::query_scalar("SELECT to_regclass('public.factories') IS NULL")
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(factories_absent);
}

#[sqlx::test(migrations = false)]
async fn populated_immutable_history_migrates_without_content_changes(pool: PgPool) {
    pre_ownership_migrator().run(&pool).await.unwrap();
    let blueprint = Uuid::now_v7();
    let run = Uuid::now_v7();
    let human = Uuid::now_v7();
    let attestation = Uuid::now_v7();
    let line = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO blueprint_versions(id,name,version,definition,content_sha256)
         VALUES($1,'history','one','{}',$2)",
    )
    .bind(blueprint)
    .bind([1_u8; 32].as_slice())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO workflow_runs(id,blueprint_version_id,status,input,input_sha256)
         VALUES($1,$2,'awaiting_approval','{}',$3)",
    )
    .bind(run)
    .bind(blueprint)
    .bind([2_u8; 32].as_slice())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO node_executions(run_id,node_id,status) VALUES($1,'review','awaiting_approval')")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO human_identities(id,display_name) VALUES($1,'Synthetic Reviewer')")
        .bind(human)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO human_approval_gates
          (run_id,node_id,contract_version,policy_version,subject,subject_sha256,status)
         VALUES($1,'review','v1','v1','{}',$2,'waiting')",
    )
    .bind(run)
    .bind([3_u8; 32].as_slice())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO approval_attestations
          (id,run_id,node_id,subject_sha256,policy_version,human_identity_id,
           source_adapter,provider_subject,provider_interaction_id,decision,decided_at)
         VALUES($1,$2,'review',$3,'v1',$4,'discord','synthetic-user',
                'synthetic-interaction','approve',now())",
    )
    .bind(attestation)
    .bind(run)
    .bind([3_u8; 32].as_slice())
    .bind(human)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO production_lines(id) VALUES($1)")
        .bind(line)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO production_line_versions
          (line_id,version,draft_revision,definition,content_sha256)
         VALUES($1,1,1,'{\"stable\":true}',$2)",
    )
    .bind(line)
    .bind([4_u8; 32].as_slice())
    .execute(&pool)
    .await
    .unwrap();

    let before: Vec<(String, Vec<u8>)> = sqlx::query(
        "SELECT definition::text AS body, content_sha256 AS digest
         FROM production_line_versions WHERE line_id=$1",
    )
    .bind(line)
    .fetch_all(&pool)
    .await
    .unwrap()
    .into_iter()
    .map(|row| (row.get("body"), row.get("digest")))
    .collect();

    ALL_MIGRATIONS.run(&pool).await.unwrap();

    let after: Vec<(String, Vec<u8>)> = sqlx::query(
        "SELECT definition::text AS body, content_sha256 AS digest
         FROM production_line_versions WHERE line_id=$1 AND factory_id IS NOT NULL",
    )
    .bind(line)
    .fetch_all(&pool)
    .await
    .unwrap()
    .into_iter()
    .map(|row| (row.get("body"), row.get("digest")))
    .collect();
    assert_eq!(after, before);
    let attestation_owned: bool =
        sqlx::query_scalar("SELECT factory_id IS NOT NULL FROM approval_attestations WHERE id=$1")
            .bind(attestation)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(attestation_owned);
    assert!(
        sqlx::query("UPDATE approval_attestations SET policy_version='changed' WHERE id=$1")
            .bind(attestation)
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM production_line_versions WHERE line_id=$1")
            .bind(line)
            .execute(&pool)
            .await
            .is_err()
    );
}

#[sqlx::test(migrations = false)]
async fn disabled_immutable_trigger_aborts_ownership_migration_atomically(pool: PgPool) {
    pre_ownership_migrator().run(&pool).await.unwrap();
    sqlx::query(
        "ALTER TABLE approval_attestations
         DISABLE TRIGGER approval_attestations_immutable_update",
    )
    .execute(&pool)
    .await
    .unwrap();

    let error = ALL_MIGRATIONS.run(&pool).await.unwrap_err().to_string();
    assert!(error.contains("immutable history trigger state is inconsistent"));
    assert_ownership_migration_rolled_back(&pool).await;
}

#[sqlx::test(migrations = false)]
async fn unexpected_immutable_trigger_definition_aborts_ownership_migration(pool: PgPool) {
    pre_ownership_migrator().run(&pool).await.unwrap();
    sqlx::query(
        "ALTER TRIGGER production_line_versions_immutable ON production_line_versions
         RENAME TO unexpected_immutable_trigger",
    )
    .execute(&pool)
    .await
    .unwrap();

    let error = ALL_MIGRATIONS.run(&pool).await.unwrap_err().to_string();
    assert!(error.contains("immutable history trigger state is inconsistent"));
    assert_ownership_migration_rolled_back(&pool).await;
}
