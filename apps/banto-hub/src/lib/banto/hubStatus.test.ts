import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('@banto/admin-core', () => ({
	getAuthProvider: () => ({ getToken: () => 'token' }),
	ProviderError: class ProviderError extends Error {
		constructor(readonly body: { message?: string }) {
			super(body.message);
		}
	}
}));
vi.mock('./setup', () => ({ CSRF_HEADER: { 'X-Banto-Client': 'test' } }));

import { getCollectionTiming } from './hubStatus';

describe('getCollectionTiming', () => {
	afterEach(() => vi.unstubAllGlobals());

	it('bearer 付きで GET /api/collection/timing を読み、そのまま返す', async () => {
		const body = { running: false, groups: [] };
		const fetchMock = vi.fn(async () => new Response(JSON.stringify(body), { status: 200 }));
		vi.stubGlobal('fetch', fetchMock);
		const signal = new AbortController().signal;
		await expect(getCollectionTiming(signal)).resolves.toEqual(body);
		expect(fetchMock).toHaveBeenCalledWith('/api/collection/timing', {
			method: 'GET',
			headers: { 'X-Banto-Client': 'test', Authorization: 'Bearer token' },
			signal
		});
	});

	it('失敗の応答は reject する（空の一覧にしない）', async () => {
		vi.stubGlobal('fetch', async () => new Response('', { status: 500 }));
		await expect(getCollectionTiming()).rejects.toThrow('500');
	});
});
