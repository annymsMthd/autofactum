import {cleanup, render, screen, waitFor} from '@testing-library/react';
import {axe} from 'jest-axe';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {MemoryRouter} from 'react-router-dom';
import {App} from './App';

function responseFor(path: string): unknown {
  if (path === '/v1/runs') return {runs: []};
  if (path === '/v1/approvals')
    return {approvals: [], pull_request_gates: [], discord_human_gates: [], github_merges: []};
  if (path === '/v1/automation/settings') return {repository: '', poll_interval_seconds: 30};
  if (path === '/v1/model-providers/openclaw') return {status: 'not_configured'};
  if (path === '/v1/model-providers/openai')
    return {status: 'not_configured', available_models: []};
  if (path === '/v1/github/settings' || path === '/v1/github/merge-settings')
    return {status: 'not_configured', repositories: [], available_repositories: []};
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
  await screen.findByRole('heading', {name: heading});
  await waitFor(() => expect(screen.queryByRole('alert')).not.toBeInTheDocument());
  expect((await axe(container)).violations).toEqual([]);
}

describe('application routes', () => {
  it('renders an accessible Factory Floor', async () => {
    await expectAccessibleRoute('/', /Factory Floor/i);
  });

  it('renders accessible Discord management on a direct route', async () => {
    await expectAccessibleRoute('/discord', /^Discord$/i);
  });
});
