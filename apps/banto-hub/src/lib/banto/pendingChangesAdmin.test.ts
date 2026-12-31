import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('@banto/admin-core', () => ({
	getAuthProvider: () => ({ getToken: () => null }),
	ProviderError: class ProviderError extends Error {
		constructor(readonly body: { message: string }) {
			super(body.message);
		}
	}
}));
vi.mock('./setup', () => ({ CSRF_HEADER: {} }));

import { applyPendingChange } from './pendingChangesAdmin';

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

	it('知らない形は状態の行を出す', async () => {
		reply({ error: 'other', message: 'x' });
		await expect(applyPendingChange(1)).rejects.toThrow('409 Conflict');
	});
});
