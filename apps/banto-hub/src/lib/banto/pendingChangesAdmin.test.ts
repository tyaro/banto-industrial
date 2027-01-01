import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('@banto/admin-core', () => ({
	getAuthProvider: () => ({ getToken: () => null }),
	ProviderError: class ProviderError extends Error {
		constructor(readonly body: { kind: string; message: string }) {
			// 本物と同じく、`conflict` はサーバーの文を使わない。
			super(body.kind === 'conflict' ? '競合しました' : body.message);
		}
	}
}));
vi.mock('./setup', () => ({ CSRF_HEADER: {} }));

import {
	applyPendingChange,
	cancelPendingChange,
	requeuePendingChange
} from './pendingChangesAdmin';

afterEach(() => vi.unstubAllGlobals());

describe('applyPendingChange の 409', () => {
	const reply = (body: unknown) =>
		vi.stubGlobal(
			'fetch',
			vi.fn(async () => Response.json(body, { status: 409, statusText: 'Conflict' }))
		);

	it.each(['pending_apply_unconfirmed', 'pending_apply_conflict', 'pending_apply_old_form'])(
		'%s はサーバーの文を出す',
		async (error) => {
			reply({ error, message: '破棄して作り直してください' });
			await expect(applyPendingChange(1)).rejects.toThrow('破棄して作り直してください');
		}
	);

	it.each([applyPendingChange, cancelPendingChange, requeuePendingChange])(
		'状態違い（kind: conflict）は %o でもサーバーの文を出す',
		async (request) => {
			reply({ kind: 'conflict', message: 'この変更は適用済みです。' });
			await expect(request(1)).rejects.toThrow('この変更は適用済みです。');
		}
	);

	it('知らない形は状態の行を出す', async () => {
		reply({ error: 'other', message: 'x' });
		await expect(applyPendingChange(1)).rejects.toThrow('409 Conflict');
	});
});
