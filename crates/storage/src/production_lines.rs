use autofactum_workflow_schema::{LineDraft, ProductionLineError, PublishedLineVersion};
use serde::Serialize;
use serde_json::Value;
use sqlx::{Row, postgres::PgRow};
use thiserror::Error;
use uuid::Uuid;

use crate::PgRunRepository;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProductionLineRecord {
    pub id: Uuid,
    pub draft_revision: i64,
    pub definition: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProductionLineVersionRecord {
    pub line_id: Uuid,
    pub version: i64,
    pub draft_revision: i64,
    pub definition: Value,
    pub content_sha256: [u8; 32],
}

#[derive(Debug, Error)]
pub enum ProductionLineStoreError {
    #[error("database operation failed")]
    Database(#[from] sqlx::Error),
    #[error("Factory scope resolution failed")]
    FactoryScope(#[from] crate::StoreError),
    #[error("production line schema validation failed")]
    Schema(#[from] ProductionLineError),
    #[error("production line serialization failed")]
    Json(#[from] serde_json::Error),
    #[error("production line not found")]
    LineNotFound,
    #[error("published production line version not found")]
    VersionNotFound,
    #[error("stale production line draft revision")]
    StaleRevision,
    #[error("published production line content conflicts with its digest")]
    DigestConflict,
    #[error("database contained an invalid sha256 digest")]
    InvalidDigest,
}

impl PgRunRepository {
    pub async fn create_production_line(
        &self,
        id: Uuid,
        draft: &LineDraft,
    ) -> Result<ProductionLineRecord, ProductionLineStoreError> {
        let definition = validated_definition(draft)?;
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;
        sqlx::query("INSERT INTO production_lines (id, factory_id) VALUES ($1, $2)")
            .bind(id)
            .bind(factory_id.into_uuid())
            .execute(&mut *transaction)
            .await?;
        sqlx::query(
            "INSERT INTO production_line_drafts (line_id, revision, definition, factory_id)
             VALUES ($1, 1, $2, $3)",
        )
        .bind(id)
        .bind(&definition)
        .bind(factory_id.into_uuid())
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(ProductionLineRecord {
            id,
            draft_revision: 1,
            definition,
        })
    }

    pub async fn list_production_lines(
        &self,
    ) -> Result<Vec<ProductionLineRecord>, ProductionLineStoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "SELECT l.id, d.revision, d.definition
             FROM production_lines l
             JOIN production_line_drafts d
               ON d.factory_id = l.factory_id AND d.line_id = l.id
             WHERE l.factory_id = $1
             ORDER BY l.created_at, l.id",
        )
        .bind(factory_id.into_uuid())
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(decode_production_line)
        .collect()
    }

    pub async fn load_production_line(
        &self,
        id: Uuid,
    ) -> Result<ProductionLineRecord, ProductionLineStoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "SELECT l.id, d.revision, d.definition
             FROM production_lines l
             JOIN production_line_drafts d
               ON d.factory_id = l.factory_id AND d.line_id = l.id
             WHERE l.factory_id = $1 AND l.id = $2",
        )
        .bind(factory_id.into_uuid())
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(ProductionLineStoreError::LineNotFound)?;
        decode_production_line(row)
    }

    pub async fn update_production_line_draft(
        &self,
        id: Uuid,
        expected_revision: i64,
        draft: &LineDraft,
    ) -> Result<ProductionLineRecord, ProductionLineStoreError> {
        let definition = validated_definition(draft)?;
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;
        let exists = sqlx::query(
            "SELECT id FROM production_lines WHERE factory_id = $1 AND id = $2 FOR UPDATE",
        )
        .bind(factory_id.into_uuid())
        .bind(id)
        .fetch_optional(&mut *transaction)
        .await?;
        if exists.is_none() {
            return Err(ProductionLineStoreError::LineNotFound);
        }
        let row = sqlx::query(
            "UPDATE production_line_drafts
             SET definition = $4, revision = revision + 1, updated_at = now()
             WHERE factory_id = $1 AND line_id = $2 AND revision = $3
             RETURNING line_id AS id, revision, definition",
        )
        .bind(factory_id.into_uuid())
        .bind(id)
        .bind(expected_revision)
        .bind(&definition)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(ProductionLineStoreError::StaleRevision)?;
        sqlx::query(
            "UPDATE production_lines SET updated_at = now() WHERE factory_id = $1 AND id = $2",
        )
        .bind(factory_id.into_uuid())
        .bind(id)
        .execute(&mut *transaction)
        .await?;
        let record = decode_production_line(row)?;
        transaction.commit().await?;
        Ok(record)
    }

    pub async fn publish_production_line(
        &self,
        id: Uuid,
        expected_revision: i64,
        published: &PublishedLineVersion,
    ) -> Result<ProductionLineVersionRecord, ProductionLineStoreError> {
        let canonical_definition: Value = serde_json::from_slice(published.canonical_json())?;
        let content_sha256 = published.content_digest();
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;
        let exists = sqlx::query(
            "SELECT id FROM production_lines WHERE factory_id = $1 AND id = $2 FOR UPDATE",
        )
        .bind(factory_id.into_uuid())
        .bind(id)
        .fetch_optional(&mut *transaction)
        .await?;
        if exists.is_none() {
            return Err(ProductionLineStoreError::LineNotFound);
        }
        let revision: i64 = sqlx::query_scalar(
            "SELECT revision FROM production_line_drafts WHERE factory_id = $1 AND line_id = $2",
        )
        .bind(factory_id.into_uuid())
        .bind(id)
        .fetch_one(&mut *transaction)
        .await?;
        if revision != expected_revision {
            return Err(ProductionLineStoreError::StaleRevision);
        }
        if let Some(row) = sqlx::query(
            "SELECT line_id, version, draft_revision, definition, content_sha256
             FROM production_line_versions
             WHERE factory_id = $1 AND line_id = $2 AND draft_revision = $3",
        )
        .bind(factory_id.into_uuid())
        .bind(id)
        .bind(expected_revision)
        .fetch_optional(&mut *transaction)
        .await?
        {
            let record = decode_production_line_version(row)?;
            if record.content_sha256 != content_sha256 || record.definition != canonical_definition
            {
                return Err(ProductionLineStoreError::DigestConflict);
            }
            transaction.commit().await?;
            return Ok(record);
        }
        let row = sqlx::query(
            "INSERT INTO production_line_versions
                (line_id, version, draft_revision, definition, content_sha256, factory_id)
             SELECT $2, COALESCE(MAX(version), 0) + 1, $3, $4, $5, $1
             FROM production_line_versions WHERE factory_id = $1 AND line_id = $2
             RETURNING line_id, version, draft_revision, definition, content_sha256",
        )
        .bind(factory_id.into_uuid())
        .bind(id)
        .bind(expected_revision)
        .bind(&canonical_definition)
        .bind(content_sha256.as_slice())
        .fetch_one(&mut *transaction)
        .await?;
        let record = decode_production_line_version(row)?;
        transaction.commit().await?;
        Ok(record)
    }

    pub async fn list_production_line_versions(
        &self,
        id: Uuid,
    ) -> Result<Vec<ProductionLineVersionRecord>, ProductionLineStoreError> {
        let factory_id = self.factory_id().await?;
        if sqlx::query("SELECT id FROM production_lines WHERE factory_id = $1 AND id = $2")
            .bind(factory_id.into_uuid())
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .is_none()
        {
            return Err(ProductionLineStoreError::LineNotFound);
        }
        sqlx::query(
            "SELECT line_id, version, draft_revision, definition, content_sha256
             FROM production_line_versions WHERE factory_id = $1 AND line_id = $2 ORDER BY version",
        )
        .bind(factory_id.into_uuid())
        .bind(id)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(decode_production_line_version)
        .collect()
    }

    pub async fn load_production_line_version(
        &self,
        id: Uuid,
        version: i64,
    ) -> Result<ProductionLineVersionRecord, ProductionLineStoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "SELECT line_id, version, draft_revision, definition, content_sha256
             FROM production_line_versions WHERE factory_id = $1 AND line_id = $2 AND version = $3",
        )
        .bind(factory_id.into_uuid())
        .bind(id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(ProductionLineStoreError::VersionNotFound)?;
        decode_production_line_version(row)
    }
}

fn validated_definition(draft: &LineDraft) -> Result<Value, ProductionLineStoreError> {
    draft.validate()?;
    Ok(serde_json::to_value(draft.definition())?)
}

fn decode_production_line(row: PgRow) -> Result<ProductionLineRecord, ProductionLineStoreError> {
    let definition: Value = row.try_get("definition")?;
    let draft = LineDraft::parse(&serde_json::to_string(&definition)?)?;
    draft.validate()?;
    Ok(ProductionLineRecord {
        id: row.try_get("id")?,
        draft_revision: row.try_get("revision")?,
        definition,
    })
}

fn decode_production_line_version(
    row: PgRow,
) -> Result<ProductionLineVersionRecord, ProductionLineStoreError> {
    let definition: Value = row.try_get("definition")?;
    let stored_digest: Vec<u8> = row.try_get("content_sha256")?;
    let content_sha256: [u8; 32] = stored_digest
        .try_into()
        .map_err(|_| ProductionLineStoreError::InvalidDigest)?;
    let published = LineDraft::parse(&serde_json::to_string(&definition)?)?.publish()?;
    if published.content_digest() != content_sha256 {
        return Err(ProductionLineStoreError::DigestConflict);
    }
    Ok(ProductionLineVersionRecord {
        line_id: row.try_get("line_id")?,
        version: row.try_get("version")?,
        draft_revision: row.try_get("draft_revision")?,
        definition,
        content_sha256,
    })
}

#[cfg(test)]
mod tests {
    use autofactum_workflow_schema::LineDraft;
    use serde_json::{Value, json};
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::{MIGRATOR, PgRunRepository, ProductionLineStoreError};

    fn definition() -> Value {
        serde_json::from_str(include_str!(
            "../../../examples/epic-delivery-production-line.json"
        ))
        .unwrap()
    }

    fn draft(value: &Value) -> LineDraft {
        LineDraft::parse(&serde_json::to_string(value).unwrap()).unwrap()
    }

    #[test]
    fn embeds_production_line_migration() {
        let versions: Vec<i64> = MIGRATOR.iter().map(|migration| migration.version).collect();
        assert_eq!(versions, (1_i64..=23).collect::<Vec<_>>());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn drafts_are_durable_and_expected_revision_is_atomic(pool: PgPool) {
        let id = Uuid::now_v7();
        let repository = PgRunRepository::new(pool.clone());
        let initial = definition();
        let created = repository
            .create_production_line(id, &draft(&initial))
            .await
            .unwrap();
        assert_eq!(created.draft_revision, 1);
        drop(repository);
        let repository = PgRunRepository::new(pool);
        assert_eq!(repository.load_production_line(id).await.unwrap(), created);

        let mut first = definition();
        first["metadata"]["description"] = json!("first writer");
        let mut second = definition();
        second["metadata"]["description"] = json!("second writer");
        let first_draft = draft(&first);
        let second_draft = draft(&second);
        let (a, b) = tokio::join!(
            repository.update_production_line_draft(id, 1, &first_draft),
            repository.update_production_line_draft(id, 1, &second_draft)
        );
        assert_ne!(a.is_ok(), b.is_ok());
        let error = if let Err(error) = a {
            error
        } else {
            b.unwrap_err()
        };
        assert!(matches!(error, ProductionLineStoreError::StaleRevision));
        assert_eq!(
            repository
                .load_production_line(id)
                .await
                .unwrap()
                .draft_revision,
            2
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn publication_is_idempotent_monotonic_and_immutable(pool: PgPool) {
        let id = Uuid::now_v7();
        let repository = PgRunRepository::new(pool.clone());
        let initial = definition();
        repository
            .create_production_line(id, &draft(&initial))
            .await
            .unwrap();
        let published = draft(&initial).publish().unwrap();
        let (a, b) = tokio::join!(
            repository.publish_production_line(id, 1, &published),
            repository.publish_production_line(id, 1, &published)
        );
        let first = a.unwrap();
        assert_eq!(first, b.unwrap());
        assert_eq!(first.content_sha256, published.content_digest());
        assert_eq!(
            repository
                .list_production_line_versions(id)
                .await
                .unwrap()
                .len(),
            1
        );

        let mut changed = initial;
        changed["metadata"]["description"] = json!("second version");
        repository
            .update_production_line_draft(id, 1, &draft(&changed))
            .await
            .unwrap();
        let second = repository
            .publish_production_line(id, 2, &draft(&changed).publish().unwrap())
            .await
            .unwrap();
        assert_eq!(second.version, 2);
        assert_eq!(second.draft_revision, 2);
        assert_eq!(
            repository
                .load_production_line_version(id, 2)
                .await
                .unwrap(),
            second
        );

        let update = sqlx::query(
            "UPDATE production_line_versions SET definition = '{}'::jsonb
             WHERE line_id = $1 AND version = 1",
        )
        .bind(id)
        .execute(&pool)
        .await;
        assert!(update.is_err());
        let delete =
            sqlx::query("DELETE FROM production_line_versions WHERE line_id = $1 AND version = 1")
                .bind(id)
                .execute(&pool)
                .await;
        assert!(delete.is_err());
    }
}
