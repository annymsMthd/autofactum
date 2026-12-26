import {PrivateReviewEvidence} from '../components/PrivateReviewEvidence';
import {useCallback, useEffect, useState} from 'react';
import {useSearchParams} from 'react-router-dom';
import {api, jsonRequest, submitManifest} from '../api/client';
import type {
  Approval,
  ApprovalData,
  Destination,
  DiscordSettings,
  RunDetails,
  RunSummary,
  StatusSettings
} from '../api/types';

type RunsResponse = {runs: RunSummary[]};
type SetupStart = {action_url: string; manifest: string};
type ApprovalScope = {
  connection: string;
  guild_id: string;
  channel_id: string;
  thread_id?: string;
};
type Automation = {
  status?: string;
  target_repository?: string;
  workflow_repository?: string;
  workflow_path?: string;
  workflow_ref?: string;
  approval_scope?: ApprovalScope;
};
type DiscordConnectionsResponse = {connections: DiscordSettings[]};
type OpenClaw = {status: string; endpoint?: string; agent_id?: string};
type OpenAi = {status: string; selected_model?: string; available_models?: string[]};

type ApprovalDestinationOption = {value: string; label: string};

function approvalScopeValue(scope?: ApprovalScope): string {
  if (!scope) return '';
  return JSON.stringify({
    connection: scope.connection,
    guild_id: scope.guild_id,
    channel_id: scope.channel_id,
    ...(scope.thread_id ? {thread_id: scope.thread_id} : {})
  });
}

function approvalDestinationOptions(connections: DiscordSettings[]): ApprovalDestinationOption[] {
  return connections.flatMap((connection) => {
    if (connection.status !== 'ready' || !connection.id) return [];
    return connection.destinations.map((destination: Destination) => {
      const scope: ApprovalScope = {
        connection: connection.id as string,
        guild_id: destination.guildId,
        channel_id: destination.channelId,
        ...(destination.threadId ? {thread_id: destination.threadId} : {})
      };
      const target = destination.threadId
        ? `${destination.guildId}/${destination.channelId}/${destination.threadId}`
        : `${destination.guildId}/${destination.channelId}`;
      return {value: approvalScopeValue(scope), label: `${connection.id} · ${target}`};
    });
  });
}

const emptyApprovals: ApprovalData = {
  approvals: [],
  discord_human_gates: [],
  github_merges: [],
  pull_request_gates: []
};

function Status({value}: {value: string}) {
  return <span className={`badge ${value}`}>{value}</span>;
}

function ErrorBanner({message, clear}: {message: string; clear: () => void}) {
  return (
    <div className="error-banner" role="alert">
      <span>{message}</span>
      <button type="button" onClick={clear} aria-label="Dismiss error">
        Dismiss
      </button>
    </div>
  );
}

function GithubSettings({
  title,
  settings,
  role,
  reload,
  onError,
  hidden = false
}: {
  title: string;
  settings: StatusSettings | null;
  role: 'target' | 'source' | 'merge';
  reload: () => Promise<void>;
  onError: (error: unknown) => void;
  hidden?: boolean;
}) {
  const [selected, setSelected] = useState<string[]>([]);
  useEffect(() => setSelected(settings?.repositories ?? []), [settings]);
  const merge = role === 'merge';
  const source = role === 'source';
  const settingsPath = source
    ? '/v1/github/workflow-source/settings'
    : merge
      ? '/v1/github/merge-settings'
      : '/v1/github/settings';
  const repositoriesPath = source
    ? '/v1/github/workflow-source/repositories'
    : merge
      ? '/v1/github/merge-repositories'
      : '/v1/github/repositories';
  const setupPath = source
    ? '/v1/github/workflow-source/setup/start'
    : merge
      ? '/v1/github/merge-setup/start'
      : '/v1/github/setup/start';

  async function start() {
    const path = setupPath;
    const setup = await api<SetupStart>(path, {method: 'POST'});
    submitManifest(setup.action_url, setup.manifest);
  }
  async function saveRepositories() {
    await api(
      repositoriesPath,
      jsonRequest('PUT', {repositories: selected})
    );
    await reload();
  }
  async function disconnect() {
    if (!window.confirm(`Disconnect ${title}? Historical lineage remains.`)) return;
    const result = await api<{uninstall_url?: string}>(
      settingsPath,
      {method: 'DELETE'}
    );
    await reload();
    if (
      !merge &&
      result.uninstall_url &&
      window.confirm('Open GitHub to uninstall the App installation too?')
    ) {
      window.open(result.uninstall_url, '_blank', 'noopener,noreferrer');
    }
  }
  const run = (action: () => Promise<void>) => () => action().catch(onError);
  return (
    <section
      id={source ? 'github-workflow-source-settings' : merge ? 'github-merge-settings' : 'github-settings'}
      className="wide"
      hidden={hidden}
    >
      <h2>{title}</h2>
      <div className="content settings-grid">
        {!settings ? (
          <p className="empty">Loading…</p>
        ) : (
          <>
            <div>
              <div className="row">
                <strong>{settings.app_slug || 'No GitHub App connected'}</strong>
                <Status value={settings.status} />
              </div>
              {settings.installation_id ? (
                <p className="mono">Installation {settings.installation_id}</p>
              ) : null}
              {settings.provider_subject ? (
                <p className="mono">Identity {settings.provider_subject}</p>
              ) : null}
              {settings.status === 'not_configured' ? (
                <p className="muted">
                  Create a private, least-privilege GitHub App without copying credentials into the
                  browser.
                </p>
              ) : null}
              {settings.status === 'installation_required' ? (
                <p className="muted">
                  The App was created. Complete its GitHub installation, then return here.
                </p>
              ) : null}
              <div className="button-row">
                {settings.status === 'repository_selection_required' ? (
                  <button className="approve" type="button" onClick={run(saveRepositories)}>
                    Save repository access
                  </button>
                ) : null}
                {settings.status === 'ready' && !merge ? (
                  <button className="approve" type="button" onClick={run(saveRepositories)}>
                    Save repository access
                  </button>
                ) : null}
                {settings.status === 'installation_required' && settings.app_slug ? (
                  <button
                    className="approve"
                    type="button"
                    onClick={() =>
                      window.location.assign(
                        `https://github.com/apps/${encodeURIComponent(String(settings.app_slug))}/installations/new`
                      )
                    }
                  >
                    Continue installation
                  </button>
                ) : null}
                <button type="button" onClick={run(start)}>
                  {settings.status === 'ready'
                    ? 'Rotate / reconnect'
                    : settings.status === 'installation_required'
                      ? 'Start over'
                      : merge
                        ? 'Create merge App'
                        : source
                          ? 'Create workflow source App'
                          : 'Create GitHub App'}
                </button>
                {settings.status !== 'not_configured' ? (
                  <button className="reject" type="button" onClick={run(disconnect)}>
                    Disconnect
                  </button>
                ) : null}
              </div>
            </div>
            <fieldset>
              <legend>Repository access</legend>
              {(settings.available_repositories ?? []).map((repository) => (
                <label className="check" key={repository}>
                  <input
                    type="checkbox"
                    checked={selected.includes(repository)}
                    onChange={(event) =>
                      setSelected((current) =>
                        event.target.checked
                          ? [...current, repository]
                          : current.filter((value) => value !== repository)
                      )
                    }
                  />
                  <span className="mono">{repository}</span>
                </label>
              ))}
              {!(settings.available_repositories ?? []).length ? (
                <p className="empty">
                  {settings.status === 'ready'
                    ? (settings.repositories ?? []).join(', ') || 'No repositories selected.'
                    : 'No installed repositories available yet.'}
                </p>
              ) : null}
            </fieldset>
          </>
        )}
      </div>
    </section>
  );
}

function ApprovalCards({
  data,
  actor,
  decide
}: {
  data: ApprovalData;
  actor: string;
  decide: (approval: Approval, decision: 'approve' | 'reject') => void;
}) {
  const total =
    data.approvals.length +
    data.pull_request_gates.length +
    data.discord_human_gates.length +
    data.github_merges.length;
  if (!total) return <p className="empty">No pending approvals.</p>;
  return (
    <>
      {data.pull_request_gates.map((gate, index) => (
        <article className="card" key={`pr-${index}`}>
          <div className="row">
            <strong>{String(gate.node_id)}</strong>
            <Status value="waiting_for_pull_request_approval" />
          </div>
          <a href={String(gate.pull_request_url)} target="_blank" rel="noopener noreferrer">
            {String(gate.repository)}#{String(gate.pull_request_number)}
          </a>
          <pre>{JSON.stringify(gate, null, 2)}</pre>
        </article>
      ))}
      {data.discord_human_gates.map((gate, index) => (
        <article className="card" key={`discord-${index}`}>
          <div className="row">
            <strong>{String(gate.node_id)}</strong>
            <Status value={String(gate.status ?? 'waiting')} />
          </div>
          <pre>{JSON.stringify(gate, null, 2)}</pre>
        </article>
      ))}
      {data.github_merges.map((merge, index) => (
        <article className="card" key={`merge-${index}`}>
          <div className="row">
            <strong>{String(merge.node_id)}</strong>
            <Status value={String(merge.status)} />
          </div>
          <a
            href={`https://github.com/${String(merge.repository)}/pull/${String(merge.pull_request_number)}`}
            target="_blank"
            rel="noopener noreferrer"
          >
            {String(merge.repository)}#{String(merge.pull_request_number)}
          </a>
          <pre>{JSON.stringify(merge, null, 2)}</pre>
        </article>
      ))}
      {data.approvals.map((approval) => (
        <article className="card" key={`${approval.run_id}-${approval.node_id}`}>
          <div className="row">
            <strong>{approval.node_id}</strong>
            <Status value={approval.policy} />
          </div>
          <pre>
            Run: {approval.run_id}
            {'\n'}Action SHA-256: {approval.action_sha256}
          </pre>
          <div className="button-row">
            <button
              className="approve"
              type="button"
              disabled={!actor.trim()}
              onClick={() => decide(approval, 'approve')}
            >
              Approve exact action
            </button>
            <button
              className="reject"
              type="button"
              disabled={!actor.trim()}
              onClick={() => decide(approval, 'reject')}
            >
              Reject
            </button>
          </div>
        </article>
      ))}
    </>
  );
}

export function FactoryFloorPage({area}: {area: 'operations' | 'automation' | 'integrations'}) {
  const [runs, setRuns] = useState<RunSummary[]>([]);
  const [selectedRun, setSelectedRun] = useState<string>();
  const [details, setDetails] = useState<RunDetails>();
  const [approvals, setApprovals] = useState<ApprovalData>(emptyApprovals);
  const [actor, setActor] = useState('factory-floor-operator');
  const [github, setGithub] = useState<StatusSettings | null>(null);
  const [workflowSource, setWorkflowSource] = useState<StatusSettings | null>(null);
  const [merge, setMerge] = useState<StatusSettings | null>(null);
  const [automation, setAutomation] = useState<Automation | null>(null);
  const [discordConnections, setDiscordConnections] = useState<DiscordSettings[]>([]);
  const [openclaw, setOpenclaw] = useState<OpenClaw | null>(null);
  const [openai, setOpenai] = useState<OpenAi | null>(null);
  const [openclawToken, setOpenclawToken] = useState('');
  const [openaiKey, setOpenaiKey] = useState('');
  const [error, setError] = useState('');
  const [searchParams, setSearchParams] = useSearchParams();

  const showError = useCallback(
    (value: unknown) => setError(value instanceof Error ? value.message : 'Unexpected error'),
    []
  );
  const loadRuns = useCallback(async () => setRuns((await api<RunsResponse>('/v1/runs')).runs), []);
  const loadApprovals = useCallback(
    async () => setApprovals(await api<ApprovalData>('/v1/approvals')),
    []
  );
  const loadGithub = useCallback(
    async () => setGithub(await api<StatusSettings>('/v1/github/settings')),
    []
  );
  const loadWorkflowSource = useCallback(
    async () =>
      setWorkflowSource(await api<StatusSettings>('/v1/github/workflow-source/settings')),
    []
  );
  const loadMerge = useCallback(
    async () => setMerge(await api<StatusSettings>('/v1/github/merge-settings')),
    []
  );
  const loadAutomation = useCallback(
    async () => setAutomation(await api<Automation>('/v1/automation/settings')),
    []
  );
  const loadDiscordConnections = useCallback(
    async () =>
      setDiscordConnections(
        (await api<DiscordConnectionsResponse>('/v1/discord/connections')).connections
      ),
    []
  );
  const loadOpenClaw = useCallback(
    async () => setOpenclaw(await api<OpenClaw>('/v1/model-providers/openclaw')),
    []
  );
  const loadOpenAi = useCallback(
    async () => setOpenai(await api<OpenAi>('/v1/model-providers/openai')),
    []
  );

  useEffect(() => {
    const load = () =>
      Promise.all([
        loadRuns(),
        loadApprovals(),
        loadGithub(),
        loadWorkflowSource(),
        loadMerge(),
        loadAutomation(),
        loadDiscordConnections(),
        loadOpenClaw(),
        loadOpenAi()
      ]).catch(showError);
    void load();
    const timer = window.setInterval(
      () => Promise.all([loadRuns(), loadApprovals()]).catch(showError),
      10_000
    );
    return () => window.clearInterval(timer);
  }, [
    loadApprovals,
    loadAutomation,
    loadDiscordConnections,
    loadGithub,
    loadWorkflowSource,
    loadMerge,
    loadOpenAi,
    loadOpenClaw,
    loadRuns,
    showError
  ]);

  async function inspect(runId: string, updateLocation = true) {
    setSelectedRun(runId);
    if (updateLocation) setSearchParams({run: runId});
    setDetails(await api<RunDetails>(`/v1/runs/${encodeURIComponent(runId)}`));
  }

  const requestedRun = searchParams.get('run');
  useEffect(() => {
    if (!requestedRun || requestedRun === selectedRun) return;
    setSelectedRun(requestedRun);
    void api<RunDetails>(`/v1/runs/${encodeURIComponent(requestedRun)}`)
      .then(setDetails)
      .catch(showError);
  }, [requestedRun, selectedRun, showError]);
  async function decide(approval: Approval, decision: 'approve' | 'reject') {
    if (!actor.trim()) throw new Error('Decision actor is required.');
    await api(
      `/v1/runs/${encodeURIComponent(approval.run_id)}/approvals/${encodeURIComponent(approval.node_id)}`,
      jsonRequest('POST', {
        decision,
        action_sha256: approval.action_sha256,
        decided_by: actor.trim()
      })
    );
    await Promise.all([loadRuns(), loadApprovals()]);
    await inspect(approval.run_id);
  }
  async function saveAutomation(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const approvalDestination = String(form.get('approvalDestination') ?? '');
    await api(
      '/v1/automation/settings',
      jsonRequest('PUT', {
        target_repository: form.get('target'),
        workflow_repository: form.get('workflowRepository'),
        workflow_path: form.get('workflowPath'),
        workflow_ref: form.get('workflowRef'),
        approval_scope: approvalDestination ? JSON.parse(approvalDestination) : null
      })
    );
    await loadAutomation();
  }
  async function configureOpenClaw(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    await api(
      '/v1/model-providers/openclaw',
      jsonRequest('PUT', {
        endpoint: form.get('endpoint'),
        agent_id: form.get('agentId'),
        token: openclawToken
      })
    );
    setOpenclawToken('');
    await loadOpenClaw();
  }
  async function configureOpenAi(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    await api('/v1/model-providers/openai', jsonRequest('PUT', {api_key: openaiKey}));
    setOpenaiKey('');
    await loadOpenAi();
  }

  const safe = (action: () => Promise<void>) => () => action().catch(showError);
  return (
    <>
      {error ? <ErrorBanner message={error} clear={() => setError('')} /> : null}
      <main className={`dashboard area-${area}`}>
        <section hidden={area !== 'operations'}>
          <h2>Recent runs</h2>
          <div className="content">
            {runs.length ? (
              runs.map((run) => (
                <button
                  className={`run ${selectedRun === run.id ? 'active' : ''}`}
                  type="button"
                  key={run.id}
                  onClick={safe(() => inspect(run.id))}
                >
                  <span className="mono">{run.id}</span>
                  <Status value={run.status} />
                </button>
              ))
            ) : (
              <p className="empty">No runs yet.</p>
            )}
          </div>
        </section>
        <section hidden={area !== 'operations'}>
          <h2>Inspection lineage</h2>
          <div className="content">
            {details ? (
              <>
                <div className="row">
                  <span className="mono">{String(details.id ?? selectedRun)}</span>
                  <Status value={String(details.status ?? 'unknown')} />
                </div>
                {area === 'operations' && requestedRun && details.id === requestedRun ? (
                  <PrivateReviewEvidence key={requestedRun} runId={requestedRun} />
                ) : null}
                <h3>Events</h3>
                {(details.events ?? []).map((item, index) => (
                  <pre className="event" key={`event-${index}`}>
                    {JSON.stringify(item, null, 2)}
                  </pre>
                ))}
                <h3>Node artifacts</h3>
                {(details.nodes ?? []).map((item, index) => (
                  <pre className="event" key={`node-${index}`}>
                    {JSON.stringify(item, null, 2)}
                  </pre>
                ))}
              </>
            ) : (
              <p className="empty">
                Select a run to inspect its ordered events and node artifacts.
              </p>
            )}
          </div>
        </section>
        <section hidden={area !== 'operations'}>
          <h2>Pending approvals</h2>
          <div className="content">
            <label htmlFor="actor">Decision actor</label>
            <input
              id="actor"
              value={actor}
              onChange={(event) => setActor(event.target.value)}
              autoComplete="off"
            />
            <ApprovalCards
              data={approvals}
              actor={actor}
              decide={(approval, decision) => void decide(approval, decision).catch(showError)}
            />
          </div>
        </section>
        <GithubSettings
          title="GitHub target publication"
          settings={github}
          role="target"
          reload={loadGithub}
          onError={showError}
          hidden={area !== 'integrations'}
        />
        <GithubSettings
          title="GitHub workflow source"
          settings={workflowSource}
          role="source"
          reload={loadWorkflowSource}
          onError={showError}
          hidden={area !== 'integrations'}
        />
        <GithubSettings
          title="GitHub merge identity"
          settings={merge}
          role="merge"
          reload={loadMerge}
          onError={showError}
          hidden={area !== 'integrations'}
        />
        <section className="wide" hidden={area !== 'automation'}>
          <h2>Automation</h2>
          <div className="content">
            {automation ? (
              <form
                className="settings-grid"
                onSubmit={(event) => void saveAutomation(event).catch(showError)}
              >
                <div>
                  <div className="row">
                    <strong>Issue-to-PR workflow</strong>
                    <Status
                      value={automation.status === 'not_configured' ? 'not_configured' : 'ready'}
                    />
                  </div>
                  <p className="muted">Import ready issues and run a pinned workflow bundle.</p>
                </div>
                <fieldset>
                  <label>
                    Target repository
                    <select name="target" defaultValue={automation.target_repository}>
                      {(github?.available_repositories ?? []).map((item) => (
                        <option key={item}>{item}</option>
                      ))}
                    </select>
                  </label>
                  <label>
                    Workflow repository
                    <select name="workflowRepository" defaultValue={automation.workflow_repository}>
                      {(workflowSource?.available_repositories ?? []).map((item) => (
                        <option key={item}>{item}</option>
                      ))}
                    </select>
                  </label>
                  <label>
                    Workflow path
                    <input
                      name="workflowPath"
                      defaultValue={automation.workflow_path ?? 'workflows/issue-to-pr.yaml'}
                    />
                  </label>
                  <label>
                    Workflow ref
                    <input name="workflowRef" defaultValue={automation.workflow_ref ?? 'main'} />
                  </label>
                  <label>
                    Discord approval destination
                    <select
                      key={`${automation.approval_scope?.connection ?? 'none'}:${discordConnections.length}`}
                      name="approvalDestination"
                      defaultValue={approvalScopeValue(automation.approval_scope)}
                    >
                      <option value="">Not configured</option>
                      {approvalDestinationOptions(discordConnections).map((option) => (
                        <option key={option.value} value={option.value}>
                          {option.label}
                        </option>
                      ))}
                      {automation.approval_scope &&
                      !approvalDestinationOptions(discordConnections).some(
                        (option) => option.value === approvalScopeValue(automation.approval_scope)
                      ) ? (
                        <option value={approvalScopeValue(automation.approval_scope)} disabled>
                          Saved destination is no longer ready or allowlisted
                        </option>
                      ) : null}
                    </select>
                  </label>
                  <p className="muted">
                    New runs receive this exact scope. Existing runs keep their pinned input.
                  </p>
                  <button className="approve" type="submit">
                    Save automation
                  </button>
                </fieldset>
              </form>
            ) : (
              <p className="empty">Loading…</p>
            )}
          </div>
        </section>
        <section className="wide" hidden={area !== 'integrations'}>
          <h2>AI providers</h2>
          <div className="content settings-grid">
            <form onSubmit={(event) => void configureOpenClaw(event).catch(showError)}>
              <div className="row">
                <strong>OpenClaw A2A</strong>
                <Status value={openclaw?.status ?? 'loading'} />
              </div>
              <label>
                Endpoint
                <input
                  name="endpoint"
                  defaultValue={openclaw?.endpoint ?? 'http://host.docker.internal:18790/a2a/v1'}
                />
              </label>
              <label>
                Restricted agent
                <input name="agentId" defaultValue={openclaw?.agent_id ?? 'autofactum-runtime'} />
              </label>
              <label>
                Peer token
                <input
                  type="password"
                  autoComplete="new-password"
                  value={openclawToken}
                  onChange={(event) => setOpenclawToken(event.target.value)}
                />
              </label>
              <div className="button-row">
                <button className="approve" type="submit">
                  Verify and connect
                </button>
                {openclaw?.status !== 'not_configured' ? (
                  <button
                    className="reject"
                    type="button"
                    onClick={safe(async () => {
                      if (window.confirm('Disconnect Autofactum from OpenClaw?')) {
                        await api('/v1/model-providers/openclaw', {method: 'DELETE'});
                        await loadOpenClaw();
                      }
                    })}
                  >
                    Disconnect
                  </button>
                ) : null}
              </div>
            </form>
            <form onSubmit={(event) => void configureOpenAi(event).catch(showError)}>
              <div className="row">
                <strong>OpenAI</strong>
                <Status value={openai?.status ?? 'loading'} />
              </div>
              {(openai?.available_models ?? []).length ? (
                <label>
                  Model
                  <select
                    value={openai?.selected_model ?? ''}
                    onChange={(event) =>
                      void api(
                        '/v1/model-providers/openai/model',
                        jsonRequest('PUT', {model: event.target.value})
                      )
                        .then(loadOpenAi)
                        .catch(showError)
                    }
                  >
                    {openai?.available_models?.map((model) => (
                      <option key={model}>{model}</option>
                    ))}
                  </select>
                </label>
              ) : null}
              <label>
                API key
                <input
                  type="password"
                  autoComplete="new-password"
                  value={openaiKey}
                  onChange={(event) => setOpenaiKey(event.target.value)}
                />
              </label>
              <div className="button-row">
                <button className="approve" type="submit">
                  Verify and connect
                </button>
                {openai?.status !== 'not_configured' ? (
                  <button
                    className="reject"
                    type="button"
                    onClick={safe(async () => {
                      if (window.confirm('Remove the OpenAI credential?')) {
                        await api('/v1/model-providers/openai', {method: 'DELETE'});
                        await loadOpenAi();
                      }
                    })}
                  >
                    Disconnect
                  </button>
                ) : null}
              </div>
            </form>
          </div>
        </section>
      </main>
    </>
  );
}
