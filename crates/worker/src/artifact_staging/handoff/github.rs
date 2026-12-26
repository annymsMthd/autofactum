use std::sync::Arc;

use autofactum_github_adapter::{
    ExactCandidatePr, ExactGithubPublisher, ExactPrError, ExactPrState,
    GithubTargetPublicationCredential,
};

use super::{ArtifactPrObservation, ArtifactPullRequest, HandoffError};

/// Explicitly instantiated by a trusted caller; not registered with the
/// deployed workflow. Use through the verified candidate's governed handoff.
pub struct GithubArtifactPrProvider<C>(ExactGithubPublisher<C>);

impl<C: GithubTargetPublicationCredential> GithubArtifactPrProvider<C> {
    pub fn new(credentials: Arc<C>) -> Result<Self, HandoffError> {
        ExactGithubPublisher::new(credentials)
            .map(Self)
            .map_err(map_error)
    }
    #[cfg(any(test, feature = "docker-review-rehearsal"))]
    pub(crate) fn for_loopback_fixture(
        credentials: Arc<C>,
        url: &str,
    ) -> Result<Self, HandoffError> {
        ExactGithubPublisher::for_loopback_fixture(credentials, url)
            .map(Self)
            .map_err(map_error)
    }
}

fn map_error(error: ExactPrError) -> HandoffError {
    match error {
        ExactPrError::InvalidAction => HandoffError::InvalidPlan,
        ExactPrError::AuthorizationDenied => HandoffError::ApprovalMismatch,
        ExactPrError::Drift => HandoffError::RemoteDrift,
        ExactPrError::Unresolved => HandoffError::Unresolved,
    }
}

fn exact(action: &ArtifactPullRequest) -> ExactCandidatePr<'_> {
    ExactCandidatePr {
        plan: action.plan(),
        parent: action.candidate().base_sha(),
        tree: action.candidate().tree_sha(),
        modes: action.modes(),
        action_digest: action.approval_digest(),
    }
}

impl<C: GithubTargetPublicationCredential> GithubArtifactPrProvider<C> {
    pub(crate) async fn observe(
        &self,
        action: &ArtifactPullRequest,
    ) -> Result<ArtifactPrObservation, HandoffError> {
        Ok(
            match self.0.observe(exact(action)).await.map_err(map_error)? {
                ExactPrState::Absent { base_sha } => ArtifactPrObservation::Absent { base_sha },
                ExactPrState::Conflict => ArtifactPrObservation::Conflict,
                ExactPrState::Present(result) => ArtifactPrObservation::Present {
                    branch_head: result.commit_sha.clone(),
                    // The adapter returns Present only after verifying these
                    // expected identities against the remote commit and PR.
                    parent_sha: action.candidate().base_sha().to_owned(),
                    tree_sha: action.candidate().tree_sha().to_owned(),
                    action_digest: action.approval_digest(),
                    base_branch: action.plan().base_branch.clone(),
                    result: Box::new(result),
                },
            },
        )
    }

    pub(crate) async fn submit_once<F>(
        &self,
        action: &ArtifactPullRequest,
        authorize: impl Fn() -> F,
    ) -> Result<(), HandoffError>
    where
        F: Future<Output = Result<(), HandoffError>> + Send,
    {
        self.0
            .submit_once(exact(action), || {
                let check = authorize();
                async move { check.await.map_err(|_| ExactPrError::AuthorizationDenied) }
            })
            .await
            .map_err(map_error)
    }
}
