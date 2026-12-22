use autofactum_domain::{BlueprintVersionId, RunId, RunStatus};
use serde_json::Value;
use sqlx::{PgPool, Row, postgres::PgPoolOptions};
use thiserror::Error;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[derive(Debug, Clone)]
pub struct NewBlueprintVersion {
    pub id: BlueprintVersionId,
    pub name: String,
    pub version: String,
    pub definition: Value,
    pub content_sha256: [u8; 32],
}

#[derive(Debug, Clone)]
pub struct NewRun {
    pub id: RunId,
    pub blueprint_version_id: BlueprintVersionId,
    pub input: Value,
    pub input_sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunRecord {
    pub id: RunId,
    pub blueprint_version_id: BlueprintVersionId,
    pub status: RunStatus,
    pub input: Value,
    pub input_sha256: [u8; 32],
    pub revision: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunEventRecord {
    pub run_id: RunId,
    pub sequence: i64,
    pub kind: String,
    pub payload: Value,
}

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("database operation failed")]
    Database(#[from] sqlx::Error),
    #[error("run not found: {0:?}")]
    RunNotFound(RunId),
    #[error("stale run revision: expected {expected}, actual {actual}")]
    StaleRevision { expected: i64, actual: i64 },
    #[error("invalid run transition from {from:?} to {to:?}")]
    InvalidTransition { from: RunStatus, to: RunStatus },
    #[error("database contained invalid run status: {0}")]
    InvalidStatus(String),
    #[error("database contained an invalid sha256 digest")]
    InvalidDigest,
}

#[derive(Debug, Clone)]
pub struct PgRunRepository {
    pool: PgPool,
}

impl PgRunRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn insert_blueprint_version(
        &self,
        blueprint: &NewBlueprintVersion,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO blueprint_versions
                (id, name, version, definition, content_sha256)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(blueprint.id.into_uuid())
        .bind(&blueprint.name)
        .bind(&blueprint.version)
        .bind(&blueprint.definition)
        .bind(blueprint.content_sha256.as_slice())
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn create_run(&self, run: &NewRun) -> Result<RunRecord, StoreError> {
        let mut transaction = self.pool.begin().await?;

        sqlx::query(
            "INSERT INTO workflow_runs
                (id, blueprint_version_id, status, input, input_sha256, revision)
             VALUES ($1, $2, 'pending', $3, $4, 1)",
        )
        .bind(run.id.into_uuid())
        .bind(run.blueprint_version_id.into_uuid())
        .bind(&run.input)
        .bind(run.input_sha256.as_slice())
        .execute(&mut *transaction)
        .await?;

        sqlx::query(
            "INSERT INTO run_events (run_id, sequence, kind, payload)
             VALUES ($1, 1, 'run.created', $2)",
        )
        .bind(run.id.into_uuid())
        .bind(serde_json::json!({
            "blueprint_version_id": run.blueprint_version_id,
            "input_sha256": hex_digest(&run.input_sha256),
        }))
        .execute(&mut *transaction)
        .await?;

        transaction.commit().await?;

        Ok(RunRecord {
            id: run.id,
            blueprint_version_id: run.blueprint_version_id,
            status: RunStatus::Pending,
            input: run.input.clone(),
            input_sha256: run.input_sha256,
            revision: 1,
        })
    }

    pub async fn load_run(&self, run_id: RunId) -> Result<RunRecord, StoreError> {
        let row = sqlx::query(
            "SELECT id, blueprint_version_id, status, input, input_sha256, revision
             FROM workflow_runs
             WHERE id = $1",
        )
        .bind(run_id.into_uuid())
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::RunNotFound(run_id))?;

        decode_run(row)
    }

    pub async fn load_events(&self, run_id: RunId) -> Result<Vec<RunEventRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT run_id, sequence, kind, payload
             FROM run_events
             WHERE run_id = $1
             ORDER BY sequence",
        )
        .bind(run_id.into_uuid())
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                Ok(RunEventRecord {
                    run_id: RunId::from_uuid(row.try_get("run_id")?),
                    sequence: row.try_get("sequence")?,
                    kind: row.try_get("kind")?,
                    payload: row.try_get("payload")?,
                })
            })
            .collect()
    }

    pub async fn transition_run(
        &self,
        run_id: RunId,
        expected_revision: i64,
        from: RunStatus,
        to: RunStatus,
        event_kind: &str,
        event_payload: &Value,
    ) -> Result<RunRecord, StoreError> {
        if !from.can_transition_to(to) {
            return Err(StoreError::InvalidTransition { from, to });
        }

        let mut transaction = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE workflow_runs
             SET status = $1, revision = revision + 1, updated_at = now()
             WHERE id = $2 AND revision = $3 AND status = $4
             RETURNING id, blueprint_version_id, status, input, input_sha256, revision",
        )
        .bind(to.as_str())
        .bind(run_id.into_uuid())
        .bind(expected_revision)
        .bind(from.as_str())
        .fetch_optional(&mut *transaction)
        .await?;

        let Some(updated) = updated else {
            let actual = sqlx::query("SELECT revision FROM workflow_runs WHERE id = $1")
                .bind(run_id.into_uuid())
                .fetch_optional(&mut *transaction)
                .await?;

            return match actual {
                Some(row) => Err(StoreError::StaleRevision {
                    expected: expected_revision,
                    actual: row.try_get("revision")?,
                }),
                None => Err(StoreError::RunNotFound(run_id)),
            };
        };

        let record = decode_run(updated)?;
        sqlx::query(
            "INSERT INTO run_events (run_id, sequence, kind, payload)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(run_id.into_uuid())
        .bind(record.revision)
        .bind(event_kind)
        .bind(event_payload)
        .execute(&mut *transaction)
        .await?;

        transaction.commit().await?;
        Ok(record)
    }
}

pub async fn connect_and_migrate(database_url: &str) -> Result<PgPool, sqlx::Error> {
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect(database_url)
        .await?;

    MIGRATOR.run(&pool).await?;
    Ok(pool)
}

fn decode_run(row: sqlx::postgres::PgRow) -> Result<RunRecord, StoreError> {
    let status: String = row.try_get("status")?;
    let digest: Vec<u8> = row.try_get("input_sha256")?;

    Ok(RunRecord {
        id: RunId::from_uuid(row.try_get("id")?),
        blueprint_version_id: BlueprintVersionId::from_uuid(row.try_get("blueprint_version_id")?),
        status: RunStatus::try_from(status.as_str())
            .map_err(|_| StoreError::InvalidStatus(status))?,
        input: row.try_get("input")?,
        input_sha256: digest.try_into().map_err(|_| StoreError::InvalidDigest)?,
        revision: row.try_get("revision")?,
    })
}

fn hex_digest(digest: &[u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use autofactum_domain::{BlueprintVersionId, RunId, RunStatus};
    use serde_json::json;
    use sqlx::PgPool;

    use super::{MIGRATOR, NewBlueprintVersion, NewRun, PgRunRepository, StoreError};

    #[test]
    fn embeds_all_migrations() {
        let versions: Vec<i64> = MIGRATOR.iter().map(|migration| migration.version).collect();
        assert_eq!(versions, [1, 2]);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn run_state_and_events_survive_repository_restart(pool: PgPool) {
        let blueprint_id = BlueprintVersionId::new();
        let run_id = RunId::new();
        let repository = PgRunRepository::new(pool.clone());

        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint_id,
                name: "investigation-to-spec".into(),
                version: "test".into(),
                definition: json!({"nodes": []}),
                content_sha256: [1; 32],
            })
            .await
            .expect("blueprint is stored");

        let created = repository
            .create_run(&NewRun {
                id: run_id,
                blueprint_version_id: blueprint_id,
                input: json!({"proposal": "durable runs"}),
                input_sha256: [2; 32],
            })
            .await
            .expect("run is created");
        assert_eq!(created.revision, 1);
        assert_eq!(created.status, RunStatus::Pending);

        drop(repository);
        let restarted = PgRunRepository::new(pool);
        let loaded = restarted.load_run(run_id).await.expect("run reloads");
        assert_eq!(loaded, created);

        let running = restarted
            .transition_run(
                run_id,
                loaded.revision,
                RunStatus::Pending,
                RunStatus::Running,
                "run.started",
                &json!({"worker": "fixture"}),
            )
            .await
            .expect("transition commits");
        assert_eq!(running.revision, 2);
        assert_eq!(running.status, RunStatus::Running);

        let events = restarted.load_events(run_id).await.expect("events load");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].sequence, 1);
        assert_eq!(events[0].kind, "run.created");
        assert_eq!(events[1].sequence, 2);
        assert_eq!(events[1].kind, "run.started");
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn stale_transition_writes_nothing(pool: PgPool) {
        let repository = PgRunRepository::new(pool);
        let blueprint_id = BlueprintVersionId::new();
        let run_id = RunId::new();

        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint_id,
                name: "stale-test".into(),
                version: "test".into(),
                definition: json!({}),
                content_sha256: [3; 32],
            })
            .await
            .unwrap();
        repository
            .create_run(&NewRun {
                id: run_id,
                blueprint_version_id: blueprint_id,
                input: json!({}),
                input_sha256: [4; 32],
            })
            .await
            .unwrap();

        repository
            .transition_run(
                run_id,
                1,
                RunStatus::Pending,
                RunStatus::Running,
                "run.started",
                &json!({}),
            )
            .await
            .unwrap();

        let error = repository
            .transition_run(
                run_id,
                1,
                RunStatus::Pending,
                RunStatus::Running,
                "run.started-again",
                &json!({}),
            )
            .await
            .expect_err("stale transition fails");
        assert!(matches!(
            error,
            StoreError::StaleRevision {
                expected: 1,
                actual: 2
            }
        ));

        let events = repository.load_events(run_id).await.unwrap();
        assert_eq!(events.len(), 2);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn invalid_transition_writes_nothing(pool: PgPool) {
        let repository = PgRunRepository::new(pool);
        let blueprint_id = BlueprintVersionId::new();
        let run_id = RunId::new();

        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint_id,
                name: "invalid-test".into(),
                version: "test".into(),
                definition: json!({}),
                content_sha256: [5; 32],
            })
            .await
            .unwrap();
        repository
            .create_run(&NewRun {
                id: run_id,
                blueprint_version_id: blueprint_id,
                input: json!({}),
                input_sha256: [6; 32],
            })
            .await
            .unwrap();

        let error = repository
            .transition_run(
                run_id,
                1,
                RunStatus::Pending,
                RunStatus::Succeeded,
                "run.succeeded",
                &json!({}),
            )
            .await
            .expect_err("invalid transition fails");
        assert!(matches!(error, StoreError::InvalidTransition { .. }));

        let loaded = repository.load_run(run_id).await.unwrap();
        assert_eq!(loaded.status, RunStatus::Pending);
        assert_eq!(loaded.revision, 1);
        assert_eq!(repository.load_events(run_id).await.unwrap().len(), 1);
    }
}
