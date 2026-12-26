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

async fn assert_version_not_advanced(pool: &PgPool) {
    let version: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(version, 21);
    let owner_column_absent: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (
             SELECT 1 FROM information_schema.columns
              WHERE table_schema='public' AND table_name='workflow_runs'
                AND column_name='factory_id'
         )",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(owner_column_absent);
}

// Capture every seeded table plus the full SQLx history (including timestamps
// and execution times), not just the number of versions or remaining rows.
async fn populated_snapshot(pool: &PgPool) -> Vec<Vec<String>> {
    let mut snapshot = Vec::new();
    for table in [
        "_sqlx_migrations",
        "factories",
        "blueprint_versions",
        "workflow_runs",
        "node_executions",
        "human_identities",
        "human_approval_gates",
        "approval_attestations",
        "production_lines",
        "production_line_versions",
    ] {
        snapshot.push(
            sqlx::query_scalar(&format!(
                "SELECT to_jsonb(t)::text FROM {table} t ORDER BY to_jsonb(t)::text"
            ))
            .fetch_all(pool)
            .await
            .unwrap(),
        );
    }
    snapshot
}

#[sqlx::test(migrations = false)]
async fn populated_immutable_history_migrates_and_repeats_without_content_changes(pool: PgPool) {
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

    let applied: Vec<(i64, bool, Vec<u8>)> =
        sqlx::query_as("SELECT version, success, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        applied,
        ALL_MIGRATIONS
            .iter()
            .filter(|migration| !migration.migration_type.is_down_migration())
            .map(|migration| (migration.version, true, migration.checksum.to_vec()))
            .collect::<Vec<_>>(),
    );

    let upgraded = populated_snapshot(&pool).await;
    assert!(upgraded.iter().all(|rows| !rows.is_empty()));
    ALL_MIGRATIONS.run(&pool).await.unwrap();
    assert_eq!(populated_snapshot(&pool).await, upgraded);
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

#[sqlx::test(migrations = false)]
async fn duplicate_default_registry_aborts_ownership_migration_atomically(pool: PgPool) {
    pre_ownership_migrator().run(&pool).await.unwrap();
    sqlx::query(
        "CREATE TABLE factories (
            id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
            slug text NOT NULL UNIQUE CHECK (slug <> ''),
            display_name text NOT NULL CHECK (display_name <> ''),
            is_default boolean NOT NULL DEFAULT false,
            enabled boolean NOT NULL DEFAULT false,
            created_at timestamptz NOT NULL DEFAULT now(),
            updated_at timestamptz NOT NULL DEFAULT now()
         )",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO factories(slug,display_name,is_default,enabled) VALUES
         ('default','Default Factory',true,true),
         ('duplicate','Duplicate Default',true,false)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let error = ALL_MIGRATIONS.run(&pool).await.unwrap_err().to_string();
    assert!(error.contains("default Factory registry is inconsistent"));
    assert_version_not_advanced(&pool).await;
    let defaults: i64 = sqlx::query_scalar("SELECT count(*) FROM factories WHERE is_default")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(defaults, 2);
}

#[sqlx::test(migrations = false)]
async fn conflicting_connection_owners_abort_ownership_migration_atomically(pool: PgPool) {
    pre_ownership_migrator().run(&pool).await.unwrap();
    let lifecycle_owner = Uuid::now_v7();
    let credential_owner = Uuid::now_v7();
    sqlx::query("ALTER TABLE discord_connection_lifecycle ADD COLUMN factory_id uuid")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE discord_connections ADD COLUMN factory_id uuid")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO discord_connection_lifecycle(connection_id,status,factory_id)
         VALUES('conflicting-owner','ready',$1)",
    )
    .bind(lifecycle_owner)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO discord_connections
            (id,application_id,public_key,bot_token_sha256,factory_id)
         VALUES('conflicting-owner','42',$1,$2,$3)",
    )
    .bind([7_u8; 32].as_slice())
    .bind([8_u8; 32].as_slice())
    .bind(credential_owner)
    .execute(&pool)
    .await
    .unwrap();

    let error = ALL_MIGRATIONS.run(&pool).await.unwrap_err().to_string();
    assert!(error.contains("Discord connection ownership is inconsistent"));
    assert_version_not_advanced(&pool).await;
    let owners: Vec<Uuid> = sqlx::query_scalar(
        "SELECT factory_id FROM discord_connection_lifecycle
         WHERE connection_id='conflicting-owner'
         UNION ALL
         SELECT factory_id FROM discord_connections WHERE id='conflicting-owner'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(owners, vec![lifecycle_owner, credential_owner]);
}

#[sqlx::test(migrations = false)]
async fn staged_foreign_connection_owner_and_missing_defaults_abort_atomically(pool: PgPool) {
    pre_ownership_migrator().run(&pool).await.unwrap();
    let foreign_owner = Uuid::now_v7();
    sqlx::query("ALTER TABLE discord_connection_lifecycle ADD COLUMN factory_id uuid")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE discord_connections ADD COLUMN factory_id uuid")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO discord_connection_lifecycle(connection_id,status,factory_id)
         VALUES('staged-foreign-owner','disconnected',$1)",
    )
    .bind(foreign_owner)
    .execute(&pool)
    .await
    .unwrap();

    let error = ALL_MIGRATIONS.run(&pool).await.unwrap_err().to_string();
    assert!(error.contains("Discord connection ownership is inconsistent"));
    assert_version_not_advanced(&pool).await;
    let defaults: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT column_default
           FROM information_schema.columns
          WHERE table_schema='public'
            AND table_name IN ('discord_connection_lifecycle','discord_connections')
            AND column_name='factory_id'
          ORDER BY table_name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(defaults, vec![None, None]);
    let owner: Uuid = sqlx::query_scalar(
        "SELECT factory_id FROM discord_connection_lifecycle
         WHERE connection_id='staged-foreign-owner'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(owner, foreign_owner);
}

#[sqlx::test(migrations = false)]
async fn inconsistent_parent_path_aborts_ownership_migration_atomically(pool: PgPool) {
    pre_ownership_migrator().run(&pool).await.unwrap();
    sqlx::query("ALTER TABLE node_executions DROP CONSTRAINT node_executions_run_id_fkey")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO node_executions(run_id,node_id,status)
         VALUES($1,'orphaned-node','pending')",
    )
    .bind(Uuid::now_v7())
    .execute(&pool)
    .await
    .unwrap();

    let error = ALL_MIGRATIONS.run(&pool).await.unwrap_err().to_string();
    assert!(error.contains("af_path_17") || error.contains("foreign key constraint"));
    assert_ownership_migration_rolled_back(&pool).await;
    let orphan_survived: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM node_executions WHERE node_id='orphaned-node')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(orphan_survived);
}

#[sqlx::test(migrations = false)]
async fn credential_backed_legacy_bot_is_invalid_and_quarantined(pool: PgPool) {
    pre_ownership_migrator().run(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO discord_connections(id,application_id,public_key,bot_token_sha256)
         VALUES('legacy:bot','42',$1,$2)",
    )
    .bind([9_u8; 32].as_slice())
    .bind([10_u8; 32].as_slice())
    .execute(&pool)
    .await
    .unwrap();

    ALL_MIGRATIONS.run(&pool).await.unwrap();

    let credential: (String, Option<String>) = sqlx::query_as(
        "SELECT status,quarantine_reason FROM discord_connection_lifecycle
         WHERE connection_id='legacy:bot'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        credential,
        ("invalid".into(), Some("legacy_identifier_format".into()))
    );
}

#[sqlx::test(migrations = false)]
async fn history_only_legacy_bot_is_disconnected_quarantined_and_retained(pool: PgPool) {
    pre_ownership_migrator().run(&pool).await.unwrap();
    let watch_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO discord_reaction_watches
            (id,connection_id,guild_id,channel_id,provider_message_id,status)
         VALUES($1,'legacy:bot','456','789','1001','active')",
    )
    .bind(watch_id)
    .execute(&pool)
    .await
    .unwrap();

    ALL_MIGRATIONS.run(&pool).await.unwrap();

    let history: (String, Option<String>) = sqlx::query_as(
        "SELECT status,quarantine_reason FROM discord_connection_lifecycle
         WHERE connection_id='legacy:bot'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        history,
        (
            "disconnected".into(),
            Some("legacy_identifier_format".into())
        )
    );
    let retained: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM discord_reaction_watches WHERE id=$1)")
            .bind(watch_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(retained);
}
