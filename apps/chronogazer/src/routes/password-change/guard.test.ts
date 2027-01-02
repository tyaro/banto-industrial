/**
 * パスワードの変更が必要な人の行き先: `(app)` のガードと `password-change` のガードは逆向き。
 */
import { isHttpError, isRedirect } from '@sveltejs/kit';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
	ready: true,
	resolveSettled: vi.fn(),
	syncFromProvider: vi.fn(async () => {})
}));

vi.mock('#lib/banto/setup.js', () => ({ isBantoReady: () => mocks.ready }));
vi.mock('@banto/admin-core', () => ({
	getSessionController: () => ({ snapshot: {} }),
	getAuthProvider: () => ({}),
	resolveSettled: mocks.resolveSettled,
	grantFallback: vi.fn()
}));
vi.mock('#lib/settings.svelte.js', () => ({
	settings: { syncFromProvider: mocks.syncFromProvider }
}));

import { load as appLoad } from '../(app)/+layout';
import { load } from './+page';

const url = new URL('http://127.0.0.1/settings/account');
const run = (guard: unknown) =>
	(guard as (event: { url: URL }) => Promise<unknown>)({ url }).then(
		(value) => ({ value, err: null as unknown }),
		(err: unknown) => ({ value: null, err })
	);

const answer = (status: string, identity: object | null = null) => ({
	outcome: 'confirmed',
	snapshot: { status, identity, generation: 3 },
	ticket: { epoch: 1, revision: '4.0' }
});
const marked = answer('active', { id: 'u', passwordChangeRequired: true });

function expectRedirect(err: unknown, location: string): void {
	expect(isRedirect(err)).toBe(true);
	expect((err as { location: string }).location).toBe(location);
}

describe('パスワードの変更が必要な人のガード', () => {
	beforeEach(() => {
		mocks.ready = true;
		vi.clearAllMocks();
	});

	it('印があれば、(app) は設定を読まずに変更の画面へ送る', async () => {
		mocks.resolveSettled.mockResolvedValue(marked);
		expectRedirect((await run(appLoad)).err, '/password-change');
		expect(mocks.syncFromProvider).not.toHaveBeenCalled();
	});

	it('印があれば、変更の画面に留まる', async () => {
		mocks.resolveSettled.mockResolvedValue(marked);
		expect((await run(load)).value).toEqual({
			sessionGeneration: 3,
			credentialRevision: '4.0'
		});
	});

	it.each([
		['印が無ければ', answer('active', { id: 'u' }), '/'],
		['セッションが無ければ', answer('none'), '/login']
	])('%s、変更の画面から出る', async (_name, result, location) => {
		mocks.resolveSettled.mockResolvedValue(result);
		expectRedirect((await run(load)).err, location);
	});

	it('確かめられないときは、再試行できるエラー画面', async () => {
		mocks.resolveSettled.mockResolvedValue({ outcome: 'unverified', snapshot: {} });
		expect(isHttpError((await run(load)).err, 503)).toBe(true);
	});

	it('起動が終わるまでは、セッションに触れない', async () => {
		mocks.ready = false;
		expect(isHttpError((await run(load)).err, 503)).toBe(true);
		expect(mocks.resolveSettled).not.toHaveBeenCalled();
	});
});
