use super::*;
use artifact_staging::{CandidateTestReceipt, HandoffError, VerifiedCandidate};
use autofactum_script_runner::{
    CandidateCredential, CandidateRequest, CandidateResponse, MAX_CANDIDATE_REQUEST_BYTES,
    MAX_SOURCE_BYTES, MAX_SOURCE_FILES, SourceFile,
};
use autofactum_workflow_schema::WorkspaceAccess;
use std::time::Duration;

pub struct LocalCandidateTest<'a> {
    pub run_id: RunId,
    pub bundle: &'a WorkflowBundle,
    pub test_node: &'a str,
    pub input: &'a Value,
    pub resolved: &'a Value,
}

impl<A, C> Harness<A, C> {
    /// Opt-in local test handoff. The trusted caller supplies the bundle pinned
    /// for the run, its input and resolved test input. No scheduler state or
    /// approval is changed, and no provider is called by this method.
    pub async fn test_verified_candidate_local(
        &self,
        candidate: VerifiedCandidate,
        scratch_root: &Path,
        context: LocalCandidateTest<'_>,
    ) -> Result<(Value, CandidateTestReceipt), HarnessError> {
        let LocalCandidateTest {
            run_id,
            bundle,
            test_node,
            input,
            resolved,
        } = context;
        let node = bundle
            .workflow
            .spec
            .nodes
            .iter()
            .find(|node| node.id == test_node)
            .ok_or(HarnessError::InvalidNode)?;
        let script = node.script.as_ref().ok_or(HarnessError::InvalidNode)?;
        if !matches!(node.machine.as_str(), "script.shell" | "script.python")
            || node.approval.is_some()
            || !matches!(script.workspace_access, WorkspaceAccess::ReadOnly)
            || !matches!(script.working_directory.as_deref(), None | Some("."))
            || !input["repository"].as_str().is_some_and(|repository| {
                candidate
                    .receipt()
                    .matches_run(run_id, repository, &node.needs)
            })
        {
            return Err(HarnessError::InvalidNode);
        }
        let mut output = None;
        let request = ScriptRequest::from_node(node, bundle, resolved)?;
        let runner = self.runner.clone();
        let runtime = tokio::runtime::Handle::current();
        let scratch_root = scratch_root.to_owned();
        let bundle = bundle.clone();
        let node = node.clone();
        tokio::task::spawn_blocking(move || {
            let receipt = candidate.test_snapshot(
                &scratch_root,
                &node.id,
                Some((MAX_SOURCE_FILES, MAX_SOURCE_BYTES)),
                |checkout, files| {
                    let source = files
                        .into_iter()
                        .map(|(name, executable)| {
                            let bytes = std::fs::read(checkout.join(&name))
                                .map_err(|_| HandoffError::CheckoutDrift)?;
                            Ok(SourceFile::new(name, &bytes, executable))
                        })
                        .collect::<Result<Vec<_>, HandoffError>>()?;
                    let (value, digest) = runtime
                        .block_on(runner.execute_script(request, Some(source)))
                        .map_err(|_| HandoffError::TestFailed)?;
                    bundle
                        .validate_output(&node, &value)
                        .map_err(|_| HandoffError::TestFailed)?;
                    output = Some(value);
                    Ok(digest)
                },
            )?;
            Ok((output.ok_or(HandoffError::TestFailed)?, receipt))
        })
        .await
        .map_err(|_| HandoffError::TestFailed)?
    }
}

#[derive(Clone)]
pub(super) struct CandidateTransport {
    url: reqwest::Url,
    credential: CandidateCredential,
    client: Client,
}

impl<A, C> Harness<A, C> {
    /// Configure the dedicated candidate transport independently of the legacy
    /// runner. This neither enables a workflow producer nor grants Run access.
    pub fn with_candidate_runner(
        mut self,
        base_url: &str,
        token_file: &Path,
    ) -> Result<Self, HarnessError> {
        self.runner.candidate = Some(CandidateTransport::new(base_url, token_file)?);
        Ok(self)
    }
}

impl CandidateTransport {
    fn new(base_url: &str, token_file: &Path) -> Result<Self, HarnessError> {
        // No proxy, redirect, DNS or caller-supplied remote destination for
        // private repository contents in this explicitly local adapter.
        let base = base_url.strip_suffix('/').unwrap_or(base_url);
        let port = base
            .strip_prefix("http://127.0.0.1:")
            .or_else(|| base.strip_prefix("http://[::1]:"))
            .filter(|port| port.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|port| port.parse::<u16>().ok())
            .filter(|port| *port != 0)
            .ok_or(HarnessError::ScriptRejected)?;
        let host = if base.starts_with("http://[") {
            "[::1]"
        } else {
            "127.0.0.1"
        };
        let url = reqwest::Url::parse(&format!("http://{host}:{port}/execute-candidate"))
            .map_err(|_| HarnessError::ScriptRejected)?;
        let credential =
            CandidateCredential::load(token_file).map_err(|_| HarnessError::ScriptRejected)?;
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| HarnessError::ScriptRejected)?;
        Ok(Self {
            url,
            credential,
            client,
        })
    }
}

impl ScriptRunnerClient {
    pub(super) async fn execute_candidate_script(
        &self,
        request: ScriptRequest,
        source: Vec<SourceFile>,
    ) -> Result<(Value, [u8; 32]), HarnessError> {
        let transport = self
            .candidate
            .as_ref()
            .ok_or(HarnessError::ScriptRejected)?;
        if !(1..=3600).contains(&request.timeout_seconds) {
            return Err(HarnessError::ScriptRejected);
        }
        let timeout = Duration::from_secs(request.timeout_seconds + 30);
        let request = CandidateRequest {
            machine: request.machine,
            script: request.script,
            args: request.args,
            input: request.input,
            timeout_seconds: request.timeout_seconds,
            source,
        };
        let expected = request.source_digest()?;
        let body = serde_json::to_vec(&request)?;
        if body.len() > MAX_CANDIDATE_REQUEST_BYTES {
            return Err(HarnessError::ScriptRejected);
        }
        let mut response = transport
            .client
            .post(transport.url.clone())
            .timeout(timeout)
            .header(
                reqwest::header::AUTHORIZATION,
                transport.credential.authorization(),
            )
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|_| HarnessError::ScriptRejected)?;
        if !response.status().is_success() {
            return Err(HarnessError::ScriptRejected);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| HarnessError::ScriptRejected)?
        {
            if bytes.len() + chunk.len() > 2 * 1024 * 1024 {
                return Err(HarnessError::ScriptRejected);
            }
            bytes.extend_from_slice(&chunk);
        }
        let response: CandidateResponse = serde_json::from_slice(&bytes)?;
        if response.source_sha256 != expected {
            return Err(HarnessError::ScriptRejected);
        }
        Ok((response.output, parse_digest(&response.runtime_sha256)?))
    }
}
