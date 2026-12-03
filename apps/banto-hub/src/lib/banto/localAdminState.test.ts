/**
 * `localAdminState.svelte.ts` のユニットテスト。
 *
 * 守りたいこと（2026-10-04 オーナー指示）: 「サーバーがローカル管理中か」はサーバーの
 * `GET /api/local-admin/status` から取り、セッションの種別には依らない。取得に
 * 失敗したら「分からない」（`null`）で、`serverLocalAdmin` は false（欄を出さない側）。
 */
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('@banto/admin-core', () => ({
	getAuthProvider: () => ({ getToken: () => null }),
	ProviderError: class ProviderError extends Error {}
}));
vi.mock('./setup', () => ({ CSRF_HEADER: { 'X-Banto-Client': 'banto' } }));

import { localAdminState } from './localAdminState.svelte';

function mockFetch(response: { status: number; ok: boolean; body: unknown } | 'throw'): void {
	vi.stubGlobal(
		'fetch',
		vi.fn(async () => {
			if (response === 'throw') throw new TypeError('Failed to fetch');
			return {
				ok: response.ok,
				status: response.status,
				statusText: 'irrelevant',
				json: async () => response.body
			};
		})
	);
}

afterEach(() => {
	vi.unstubAllGlobals();
});

describe('localAdminState', () => {
	it('未ロックダウンなら serverLocalAdmin は true（セッションの種別には依らない）', async () => {
		mockFetch({ status: 200, ok: true, body: { lockedDown: false } });
		expect(await localAdminState.refresh()).toBe(false);
		expect(localAdminState.lockedDown).toBe(false);
		expect(localAdminState.serverLocalAdmin).toBe(true);
	});

	it('ロックダウン済みなら false', async () => {
		mockFetch({ status: 200, ok: true, body: { lockedDown: true } });
		expect(await localAdminState.refresh()).toBe(true);
		expect(localAdminState.serverLocalAdmin).toBe(false);
	});

	it('取得に失敗したら null で、serverLocalAdmin は false（分からないは出さない側）', async () => {
		mockFetch({ status: 200, ok: true, body: { lockedDown: false } });
		await localAdminState.refresh();
		mockFetch('throw');
		expect(await localAdminState.refresh()).toBeNull();
		expect(localAdminState.lockedDown).toBeNull();
		expect(localAdminState.serverLocalAdmin).toBe(false);
	});

	it('markLockedDown は問い合わせずにロックダウン済みにする', async () => {
		mockFetch({ status: 200, ok: true, body: { lockedDown: false } });
		await localAdminState.refresh();
		localAdminState.markLockedDown();
		expect(localAdminState.serverLocalAdmin).toBe(false);
		expect(fetch).toHaveBeenCalledTimes(1);
	});
});
