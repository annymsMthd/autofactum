use crate::ApiState;
use autofactum_storage::{
    ProductionLineRecord, ProductionLineStoreError, ProductionLineVersionRecord,
};
use autofactum_workflow_schema::{LineDraft, ProductionLineError};

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CreateProductionLineRequest {
    definition: serde_json::Value,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct UpdateProductionLineDraftRequest {
    expected_revision: i64,
    definition: serde_json::Value,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PublishProductionLineRequest {
    expected_revision: i64,
}

#[derive(Debug, thiserror::Error)]
enum ProductionLineApiError {
    #[error("invalid production line definition")]
    InvalidDefinition,
    #[error("invalid production line id")]
    InvalidId,
    #[error("invalid production line version")]
    InvalidVersion,
    #[error(transparent)]
    Store(#[from] ProductionLineStoreError),
}

impl From<ProductionLineError> for ProductionLineApiError {
    fn from(_: ProductionLineError) -> Self {
        Self::InvalidDefinition
    }
}

impl axum::response::IntoResponse for ProductionLineApiError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            Self::InvalidDefinition => (
                axum::http::StatusCode::BAD_REQUEST,
                "invalid production line definition",
            ),
            Self::InvalidId => (
                axum::http::StatusCode::BAD_REQUEST,
                "invalid production line id",
            ),
            Self::InvalidVersion => (
                axum::http::StatusCode::BAD_REQUEST,
                "invalid production line version",
            ),
            Self::Store(ProductionLineStoreError::LineNotFound) => (
                axum::http::StatusCode::NOT_FOUND,
                "production line not found",
            ),
            Self::Store(ProductionLineStoreError::VersionNotFound) => (
                axum::http::StatusCode::NOT_FOUND,
                "published production line version not found",
            ),
            Self::Store(
                ProductionLineStoreError::StaleRevision | ProductionLineStoreError::DigestConflict,
            ) => (
                axum::http::StatusCode::CONFLICT,
                "production line revision conflict",
            ),
            Self::Store(_) => (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "production line persistence failed",
            ),
        };
        (status, axum::Json(serde_json::json!({"error": message}))).into_response()
    }
}

pub(crate) fn router(state: ApiState) -> axum::Router {
    axum::Router::new()
        .route(
            "/v1/production-lines",
            axum::routing::get(list_production_lines).post(create_production_line),
        )
        .route(
            "/v1/production-lines/{line_id}",
            axum::routing::get(get_production_line),
        )
        .route(
            "/v1/production-lines/{line_id}/draft",
            axum::routing::put(update_production_line_draft),
        )
        .route(
            "/v1/production-lines/{line_id}/publish",
            axum::routing::post(publish_production_line),
        )
        .route(
            "/v1/production-lines/{line_id}/versions",
            axum::routing::get(list_production_line_versions),
        )
        .route(
            "/v1/production-lines/{line_id}/versions/{version}",
            axum::routing::get(get_production_line_version),
        )
        .with_state(state)
}

fn parse_line_id(value: &str) -> Result<uuid::Uuid, ProductionLineApiError> {
    uuid::Uuid::parse_str(value).map_err(|_| ProductionLineApiError::InvalidId)
}

fn validated_draft(value: &serde_json::Value) -> Result<LineDraft, ProductionLineApiError> {
    let draft = LineDraft::parse(
        &serde_json::to_string(value).map_err(|_| ProductionLineApiError::InvalidDefinition)?,
    )?;
    draft.validate()?;
    Ok(draft)
}

fn line_json(line: ProductionLineRecord) -> serde_json::Value {
    serde_json::json!({
        "id": line.id,
        "draft_revision": line.draft_revision,
        "definition": line.definition
    })
}

fn version_json(version: ProductionLineVersionRecord) -> serde_json::Value {
    let digest: String = version
        .content_sha256
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    serde_json::json!({
        "line_id": version.line_id,
        "version": version.version,
        "draft_revision": version.draft_revision,
        "definition": version.definition,
        "content_sha256": digest
    })
}

async fn create_production_line(
    axum::extract::State(state): axum::extract::State<ApiState>,
    request: Result<
        axum::Json<CreateProductionLineRequest>,
        axum::extract::rejection::JsonRejection,
    >,
) -> Result<(axum::http::StatusCode, axum::Json<serde_json::Value>), ProductionLineApiError> {
    let axum::Json(request) = request.map_err(|_| ProductionLineApiError::InvalidDefinition)?;
    let draft = validated_draft(&request.definition)?;
    let line = state
        .repository
        .create_production_line(uuid::Uuid::now_v7(), &draft)
        .await?;
    Ok((axum::http::StatusCode::CREATED, axum::Json(line_json(line))))
}

async fn list_production_lines(
    axum::extract::State(state): axum::extract::State<ApiState>,
) -> Result<axum::Json<serde_json::Value>, ProductionLineApiError> {
    let lines = state
        .repository
        .list_production_lines()
        .await?
        .into_iter()
        .map(line_json)
        .collect::<Vec<_>>();
    Ok(axum::Json(serde_json::json!({"lines": lines})))
}

async fn get_production_line(
    axum::extract::State(state): axum::extract::State<ApiState>,
    axum::extract::Path(line_id): axum::extract::Path<String>,
) -> Result<axum::Json<serde_json::Value>, ProductionLineApiError> {
    Ok(axum::Json(line_json(
        state
            .repository
            .load_production_line(parse_line_id(&line_id)?)
            .await?,
    )))
}

async fn update_production_line_draft(
    axum::extract::State(state): axum::extract::State<ApiState>,
    axum::extract::Path(line_id): axum::extract::Path<String>,
    request: Result<
        axum::Json<UpdateProductionLineDraftRequest>,
        axum::extract::rejection::JsonRejection,
    >,
) -> Result<axum::Json<serde_json::Value>, ProductionLineApiError> {
    let axum::Json(request) = request.map_err(|_| ProductionLineApiError::InvalidDefinition)?;
    if request.expected_revision < 1 {
        return Err(ProductionLineApiError::InvalidVersion);
    }
    let draft = validated_draft(&request.definition)?;
    let line = state
        .repository
        .update_production_line_draft(parse_line_id(&line_id)?, request.expected_revision, &draft)
        .await?;
    Ok(axum::Json(line_json(line)))
}

async fn publish_production_line(
    axum::extract::State(state): axum::extract::State<ApiState>,
    axum::extract::Path(line_id): axum::extract::Path<String>,
    request: Result<
        axum::Json<PublishProductionLineRequest>,
        axum::extract::rejection::JsonRejection,
    >,
) -> Result<axum::Json<serde_json::Value>, ProductionLineApiError> {
    let axum::Json(request) = request.map_err(|_| ProductionLineApiError::InvalidDefinition)?;
    if request.expected_revision < 1 {
        return Err(ProductionLineApiError::InvalidVersion);
    }
    let id = parse_line_id(&line_id)?;
    let line = state.repository.load_production_line(id).await?;
    if line.draft_revision != request.expected_revision {
        return Err(ProductionLineStoreError::StaleRevision.into());
    }
    let draft = validated_draft(&line.definition)?;
    let published = draft.publish()?;
    let version = state
        .repository
        .publish_production_line(id, request.expected_revision, &published)
        .await?;
    Ok(axum::Json(version_json(version)))
}

async fn list_production_line_versions(
    axum::extract::State(state): axum::extract::State<ApiState>,
    axum::extract::Path(line_id): axum::extract::Path<String>,
) -> Result<axum::Json<serde_json::Value>, ProductionLineApiError> {
    let versions = state
        .repository
        .list_production_line_versions(parse_line_id(&line_id)?)
        .await?
        .into_iter()
        .map(version_json)
        .collect::<Vec<_>>();
    Ok(axum::Json(serde_json::json!({"versions": versions})))
}

async fn get_production_line_version(
    axum::extract::State(state): axum::extract::State<ApiState>,
    axum::extract::Path((line_id, version)): axum::extract::Path<(String, String)>,
) -> Result<axum::Json<serde_json::Value>, ProductionLineApiError> {
    let version = version
        .parse::<i64>()
        .ok()
        .filter(|version| *version > 0)
        .ok_or(ProductionLineApiError::InvalidVersion)?;
    Ok(axum::Json(version_json(
        state
            .repository
            .load_production_line_version(parse_line_id(&line_id)?, version)
            .await?,
    )))
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use sqlx::PgPool;
    use tower::ServiceExt;

    use crate::{ApiState, router};

    fn definition() -> Value {
        serde_json::from_str(include_str!(
            "../../../examples/epic-delivery-production-line.json"
        ))
        .unwrap()
    }

    async fn json_response(response: axum::response::Response) -> Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn json_request(method: &str, path: &str, body: Value) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap()
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn production_line_http_lifecycle_is_versioned_and_sanitized(pool: PgPool) {
        let app = router(ApiState::new(pool));
        let create = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/v1/production-lines",
                json!({"definition": definition()}),
            ))
            .await
            .unwrap();
        assert_eq!(create.status(), StatusCode::CREATED);
        let created = json_response(create).await;
        assert_eq!(created["draft_revision"], 1);
        let id = created["id"].as_str().unwrap();

        let publish = app
            .clone()
            .oneshot(json_request(
                "POST",
                &format!("/v1/production-lines/{id}/publish"),
                json!({"expectedRevision": 1}),
            ))
            .await
            .unwrap();
        assert_eq!(publish.status(), StatusCode::OK);
        let published = json_response(publish).await;
        assert_eq!(published["version"], 1);
        assert_eq!(published["draft_revision"], 1);
        assert_eq!(published["content_sha256"].as_str().unwrap().len(), 64);

        let repeated = app
            .clone()
            .oneshot(json_request(
                "POST",
                &format!("/v1/production-lines/{id}/publish"),
                json!({"expectedRevision": 1}),
            ))
            .await
            .unwrap();
        assert_eq!(json_response(repeated).await, published);

        let mut changed = definition();
        changed["metadata"]["description"] = json!("updated draft");
        let update = app
            .clone()
            .oneshot(json_request(
                "PUT",
                &format!("/v1/production-lines/{id}/draft"),
                json!({"expectedRevision": 1, "definition": changed}),
            ))
            .await
            .unwrap();
        assert_eq!(update.status(), StatusCode::OK);
        assert_eq!(json_response(update).await["draft_revision"], 2);

        let stale = app
            .clone()
            .oneshot(json_request(
                "PUT",
                &format!("/v1/production-lines/{id}/draft"),
                json!({"expectedRevision": 1, "definition": definition()}),
            ))
            .await
            .unwrap();
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        assert_eq!(
            json_response(stale).await["error"],
            "production line revision conflict"
        );

        let versions = app
            .clone()
            .oneshot(
                Request::get(format!("/v1/production-lines/{id}/versions"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            json_response(versions).await["versions"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        let unknown = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/v1/production-lines",
                json!({"definition": definition(), "unexpected": true}),
            ))
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            json_response(unknown).await["error"],
            "invalid production line definition"
        );

        let missing = app
            .oneshot(
                Request::get("/v1/production-lines/00000000-0000-0000-0000-000000000000")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        let missing = json_response(missing).await;
        assert_eq!(missing["error"], "production line not found");
        assert!(!missing.to_string().contains("sqlx"));
    }
}
