import { afterEach, describe, expect, it, vi } from 'vitest';

const mode = vi.hoisted(() => ({ value: 'http' }));
const invoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('./setup', () => ({ CSRF_HEADER: {}, getBantoMode: () => mode.value }));
vi.mock('@banto/admin-core', async (importOriginal) => ({
	...(await importOriginal<typeof import('@banto/admin-core')>()),
	getAuthProvider: () => ({})
}));

import { getCollectTiming } from './collectAdmin';

describe('getCollectTiming', () => {
	afterEach(() => {
		mode.value = 'http';
		vi.unstubAllGlobals();
	});

	it('LAN ブラウザは GET /api/collect/timing を読む', async () => {
		const fetchMock = vi.fn(async () => new Response('{"state":"notRunning"}', { status: 200 }));
		vi.stubGlobal('fetch', fetchMock);
		await expect(getCollectTiming()).resolves.toEqual({ state: 'notRunning' });
		expect(fetchMock).toHaveBeenCalledWith('/api/collect/timing', expect.anything());
	});

	it('デスクトップは collect_timing を呼ぶ', async () => {
		mode.value = 'tauri';
		invoke.mockResolvedValue({ state: 'unavailable' });
		await expect(getCollectTiming()).resolves.toEqual({ state: 'unavailable' });
		expect(invoke).toHaveBeenCalledWith('collect_timing', undefined);
	});
});
