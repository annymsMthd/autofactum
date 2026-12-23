import {afterEach, describe, expect, it, vi} from 'vitest';
import {ApiError, api} from './client';

afterEach(() => vi.restoreAllMocks());

describe('api', () => {
  it('preserves a plain-text server error without attempting to parse it as JSON', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue(new Response('destination rejected', {status: 400}))
    );
    await expect(api('/v1/example')).rejects.toEqual(new ApiError('destination rejected', 400));
  });

  it('returns an empty object for an empty successful response', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(new Response(null, {status: 204})));
    await expect(api('/v1/example')).resolves.toEqual({});
  });
});
