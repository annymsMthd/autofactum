import {cleanup, render, screen, waitFor, within} from '@testing-library/react';
import {axe} from 'jest-axe';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {MemoryRouter} from 'react-router-dom';
import {App} from './App';

function responseFor(path: string): unknown {
  if (path === '/v1/runs') return {runs: []};
  if (path === '/v1/runs/test-run')
    return {id: 'test-run', status: 'running', events: [], nodes: []};
  if (path === '/v1/approvals')
    return {approvals: [], pull_request_gates: [], discord_human_gates: [], github_merges: []};
  if (path === '/v1/automation/settings')
    return {
      status: 'ready',
      target_repository: 'example/project',
      workflow_repository: 'example/workflows',
      workflow_path: 'workflows/issue-to-pr.yaml',
      workflow_ref: 'main'
    };
  if (path === '/v1/model-providers/openclaw') return {status: 'not_configured'};
  if (path === '/v1/model-providers/openai')
    return {status: 'not_configured', available_models: []};
  if (path === '/v1/github/workflow-source/settings')
    return {
      status: 'ready',
      app_slug: 'autofactum-workflow-source',
      installation_id: 42,
      repositories: ['example/workflows'],
      available_repositories: ['example/workflows']
    };
  if (path === '/v1/github/settings' || path === '/v1/github/merge-settings')
    return {status: 'not_configured', repositories: [], available_repositories: []};
  if (path === '/v1/discord/connections')
    return {
      connections: [
        {
          id: 'production',
          status: 'ready',
          destinations: [{guildId: '456', channelId: '789'}]
        }
      ]
    };
  if (path === '/v1/discord/connections/production')
    return {status: 'not_configured', destinations: []};
  if (path === '/v1/discord/humans') return {humans: []};
  if (path === '/v1/discord/identity-links') return {links: []};
  if (path === '/v1/discord/reaction-watches') return {watches: []};
  if (path === '/v1/discord/interactions') return {interactions: []};
  throw new Error(`Unexpected test request: ${path}`);
}

beforeEach(() => {
  vi.stubGlobal(
    'fetch',
    vi.fn(
      async (input: RequestInfo | URL) =>
        new Response(JSON.stringify(responseFor(String(input))), {
          status: 200,
          headers: {'content-type': 'application/json'}
        })
    )
  );
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

async function expectAccessibleRoute(route: string, heading: RegExp) {
  const {container} = render(
    <MemoryRouter initialEntries={[route]}>
      <App />
    </MemoryRouter>
  );
  await screen.findByRole('heading', {name: heading, level: 1});
  await waitFor(() => expect(screen.queryByRole('alert')).not.toBeInTheDocument());
  expect((await axe(container)).violations).toEqual([]);
}

describe('application routes', () => {
  it('renders accessible focused operator areas', async () => {
    await expectAccessibleRoute('/', /^Operations$/i);
    cleanup();
    await expectAccessibleRoute('/automation', /^Automation$/i);
    cleanup();
    await expectAccessibleRoute('/integrations', /^Integrations$/i);
    cleanup();
    await expectAccessibleRoute('/discord', /^Discord$/i);
  });

  it('exposes the shared primary navigation with an active route', async () => {
    render(
      <MemoryRouter initialEntries={['/integrations']}>
        <App />
      </MemoryRouter>
    );
    expect(await screen.findByRole('navigation', {name: 'Primary'})).toBeInTheDocument();
    expect(screen.getByRole('link', {name: 'Integrations'})).toHaveAttribute(
      'aria-current',
      'page'
    );
    expect(screen.getByRole('link', {name: 'Operations'})).toBeInTheDocument();
    expect(screen.getByRole('link', {name: 'Automation'})).toBeInTheDocument();
    expect(screen.getByRole('link', {name: 'Discord'})).toBeInTheDocument();
  });

  it('shows workflow source separately with only sanitized repository coverage', async () => {
    render(
      <MemoryRouter initialEntries={['/integrations']}>
        <App />
      </MemoryRouter>
    );
    const heading = await screen.findByRole('heading', {
      name: 'GitHub workflow source',
      level: 2
    });
    const source = within(heading.closest('section') as HTMLElement);
    expect(source.getByText('autofactum-workflow-source')).toBeInTheDocument();
    expect(source.getByText('Installation 42')).toBeInTheDocument();
    expect(source.getByText('example/workflows')).toBeInTheDocument();
    expect(source.queryByText(/token|private key|secret path/i)).not.toBeInTheDocument();
  });

  it('shows configured automation as not ready when credential coverage is unsafe', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const path = String(input);
        const body =
          path === '/v1/automation/settings'
            ? {
                ...(responseFor(path) as Record<string, unknown>),
                status: 'not_ready',
                credential_roles: {
                  workflow_source: {status: 'not_ready', repository: 'example/workflows'},
                  target_publication: {status: 'ready', repository: 'example/project'},
                  separated: true
                }
              }
            : responseFor(path);
        return new Response(JSON.stringify(body), {
          status: 200,
          headers: {'content-type': 'application/json'}
        });
      })
    );
    render(
      <MemoryRouter initialEntries={['/automation']}>
        <App />
      </MemoryRouter>
    );
    expect(await screen.findByText('not_ready')).toBeInTheDocument();
  });

  it('preserves direct run query links on the operations route', async () => {
    render(
      <MemoryRouter initialEntries={['/?run=test-run']}>
        <App />
      </MemoryRouter>
    );
    expect(await screen.findByText('test-run')).toBeInTheDocument();
    expect(screen.getByText('running')).toBeInTheDocument();
  });

  it('offers only ready allowlisted Discord approval destinations', async () => {
    render(
      <MemoryRouter initialEntries={['/automation']}>
        <App />
      </MemoryRouter>
    );
    const select = await screen.findByLabelText('Discord approval destination');
    expect(select).toHaveTextContent('Not configured');
    expect(select).toHaveTextContent('production · 456/789');
  });

  it('renders a stale saved approval destination as invalid', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const path = String(input);
        const body =
          path === '/v1/automation/settings'
            ? {
                status: 'ready',
                target_repository: 'example/project',
                workflow_repository: 'example/workflows',
                workflow_path: 'workflows/issue-to-pr.yaml',
                workflow_ref: 'main',
                approval_scope: {
                  connection: 'retired',
                  guild_id: '456',
                  channel_id: '789'
                }
              }
            : path === '/v1/discord/connections'
              ? {connections: []}
              : responseFor(path);
        return new Response(JSON.stringify(body), {
          status: 200,
          headers: {'content-type': 'application/json'}
        });
      })
    );
    render(
      <MemoryRouter initialEntries={['/automation']}>
        <App />
      </MemoryRouter>
    );
    expect(
      await screen.findByRole('option', {
        name: 'Saved destination is no longer ready or allowlisted'
      })
    ).toBeDisabled();
  });
});
