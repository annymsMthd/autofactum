use autofactum_domain::{BlueprintVersionId, RunId};
use autofactum_storage::{NewBlueprintVersion, NewRun, PgRunRepository, StoreError};
use serde_json::json;
use sqlx::PgPool;

#[sqlx::test(migrations = "./migrations")]
async fn concurrent_candidate_intakes_pin_one_digest(pool: PgPool) {
    let repository = PgRunRepository::new(pool);
    let blueprint = NewBlueprintVersion {
        id: BlueprintVersionId::new(),
        name: "candidate-intake".into(),
        version: "one".into(),
        definition: json!({}),
        content_sha256: [1; 32],
    };
    repository
        .insert_blueprint_version(&blueprint)
        .await
        .unwrap();
    let run = NewRun {
        id: RunId::new(),
        blueprint_version_id: blueprint.id,
        input: json!({}),
        input_sha256: [2; 32],
    };
    repository.create_run(&run).await.unwrap();

    // Exercise several fresh keys because the overlapping index race is timing-dependent.
    let nodes: Vec<_> = (0..32).map(|i| format!("implement-{i}")).collect();
    repository.initialize_nodes(run.id, &nodes).await.unwrap();

    for node in &nodes {
        let first = [3; 32];
        let second = [4; 32];
        let (left, right, other_left, other_right) = tokio::join!(
            repository.reserve_candidate_test_intake(run.id, node, &first),
            repository.reserve_candidate_test_intake(run.id, node, &second),
            repository.reserve_candidate_test_intake(run.id, node, &first),
            repository.reserve_candidate_test_intake(run.id, node, &second),
        );
        match (left, right, other_left, other_right) {
            (
                Ok(()),
                Err(StoreError::CandidateTestIntakeConflict),
                Ok(()),
                Err(StoreError::CandidateTestIntakeConflict),
            ) => {
                repository
                    .verify_candidate_test_intake(run.id, node, &first)
                    .await
                    .unwrap();
            }
            (
                Err(StoreError::CandidateTestIntakeConflict),
                Ok(()),
                Err(StoreError::CandidateTestIntakeConflict),
                Ok(()),
            ) => {
                repository
                    .verify_candidate_test_intake(run.id, node, &second)
                    .await
                    .unwrap();
            }
            outcome => panic!("unexpected reservation results for {node}: {outcome:?}"),
        }
    }
}
