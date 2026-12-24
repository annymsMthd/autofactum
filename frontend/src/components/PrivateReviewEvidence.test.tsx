import {act, cleanup, fireEvent, render, screen, waitFor} from '@testing-library/react';
import {afterEach, beforeEach, expect, test, vi} from 'vitest';
import {PrivateReviewEvidence} from './PrivateReviewEvidence';

const runId = 'review-run';
const base = `/v1/runs/${runId}/review-evidence`;
const token = '0'.repeat(64);
const head = 'a'.repeat(40);
const catalog = {repository: 'example/autofactum', number: 7, headSha: head, names: ['review.png']};
const fetchMock = vi.fn<typeof fetch>();
const create = vi.fn(() => 'blob:private-fixture');
const revoke = vi.fn();
const catalogResponse = () => Response.json(catalog);
const png = () => new Response('fixture', {headers: {'content-type': 'image/png'}});
const unlocked = () => screen.findByRole('button', {name: 'View review.png'});

function unlock() {
  const input = screen.getByLabelText('Private review token for this run');
  fireEvent.change(input, {target: {value: token}});
  fireEvent.click(screen.getByRole('button', {name: 'Unlock screenshots'}));
  expect(input).toHaveValue('');
}

beforeEach(() => {
  fetchMock.mockReset();
  create.mockClear();
  revoke.mockClear();
  vi.stubGlobal('fetch', fetchMock);
  Object.defineProperty(URL, 'createObjectURL', {value: create, configurable: true});
  Object.defineProperty(URL, 'revokeObjectURL', {value: revoke, configurable: true});
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

test('discovers exact private PR and displays a no-store, authenticated image via a local blob', async () => {
  fetchMock.mockResolvedValueOnce(catalogResponse()).mockResolvedValueOnce(png());
  render(<PrivateReviewEvidence runId={runId} />);
  expect(fetchMock).not.toHaveBeenCalled();
  unlock();
  fireEvent.click(await unlocked());
  const img = await screen.findByRole('img', {name: 'review.png'});
  expect(img).toHaveAttribute('src', 'blob:private-fixture');
  expect(screen.getByText(head)).toBeVisible();
  expect(fetchMock.mock.calls.map(([path]) => path)).toEqual([
    base,
    `${base}/7/${head}/review.png`
  ]);
  for (const [, options] of fetchMock.mock.calls) {
    expect(options).toMatchObject({
      headers: {Authorization: `Bearer ${token}`},
      cache: 'no-store',
      credentials: 'omit',
      mode: 'same-origin',
      redirect: 'error',
      referrerPolicy: 'no-referrer'
    });
  }
  expect(localStorage.length).toBe(0);
  expect(sessionStorage.length).toBe(0);
  fireEvent.click(screen.getByRole('button', {name: 'Lock screenshots'}));
  expect(screen.queryByRole('img')).not.toBeInTheDocument();
  expect(revoke).toHaveBeenCalledWith('blob:private-fixture');
});

test('does not show response diagnostics or private metadata after a denial', async () => {
  fetchMock.mockResolvedValueOnce(new Response('private server detail', {status: 404}));
  render(<PrivateReviewEvidence runId={runId} />);
  unlock();
  expect(await screen.findByText('Screenshots are unavailable for this run.')).toBeVisible();
  expect(screen.queryByText('private server detail')).not.toBeInTheDocument();
  expect(screen.queryByRole('img')).not.toBeInTheDocument();
});

test.each(['revoked', 'changed head'])(
  'revalidation clears rendered evidence when %s',
  async (cause) => {
    vi.useFakeTimers({toFake: ['setTimeout', 'clearTimeout']});
    fetchMock
      .mockResolvedValueOnce(catalogResponse())
      .mockResolvedValueOnce(png())
      .mockResolvedValueOnce(
        cause === 'revoked'
          ? new Response(null, {status: 404})
          : Response.json({...catalog, headSha: 'b'.repeat(40)})
      );
    render(<PrivateReviewEvidence runId={runId} />);
    unlock();
    await act(async () => {});
    fireEvent.click(screen.getByRole('button', {name: 'View review.png'}));
    await act(async () => {});
    expect(screen.getByRole('img')).toBeVisible();
    await act(async () => vi.advanceTimersByTimeAsync(15_000));
    expect(screen.queryByRole('img')).not.toBeInTheDocument();
    expect(screen.queryByText(head)).not.toBeInTheDocument();
    expect(screen.getByText('Screenshots are unavailable for this run.')).toBeVisible();
    expect(revoke).toHaveBeenCalledWith('blob:private-fixture');
  }
);

test('a run switch aborts the request and ignores a late completion', async () => {
  let finish!: (response: Response) => void;
  fetchMock.mockResolvedValueOnce(catalogResponse()).mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve;
      })
  );
  const view = render(<PrivateReviewEvidence key={runId} runId={runId} />);
  unlock();
  fireEvent.click(await unlocked());
  const signal = fetchMock.mock.calls[1]?.[1]?.signal;
  view.rerender(<PrivateReviewEvidence key="other-run" runId="other-run" />);
  expect(signal?.aborted).toBe(true);
  await act(async () => finish(png()));
  expect(create).not.toHaveBeenCalled();
  await waitFor(() =>
    expect(screen.getByRole('button', {name: 'Unlock screenshots'})).toBeVisible()
  );
  expect(screen.queryByRole('img')).not.toBeInTheDocument();
});

test('pagehide clears the private view before browser history restoration', async () => {
  fetchMock.mockResolvedValueOnce(catalogResponse()).mockResolvedValueOnce(png());
  render(<PrivateReviewEvidence runId={runId} />);
  unlock();
  fireEvent.click(await unlocked());
  await screen.findByRole('img');
  fireEvent(window, new Event('pagehide'));
  expect(screen.queryByRole('img')).not.toBeInTheDocument();
  expect(screen.getByLabelText('Private review token for this run')).toHaveValue('');
  expect(revoke).toHaveBeenCalledWith('blob:private-fixture');
});
