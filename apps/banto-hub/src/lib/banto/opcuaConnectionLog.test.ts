import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('./setup', () => ({ CSRF_HEADER: { 'X-Banto-Client': 'banto' } }));
vi.mock('@banto/admin-core', () => ({
	getAuthProvider: () => ({ getToken: () => 'test-token' }),
	ProviderError: class ProviderError extends Error {
		constructor(body: { kind: string; message?: string }) {
			super(body.message ?? body.kind);
		}
	}
}));

import {
	detailLabel,
	emptyLogNote,
	outcomeLabel,
	protectionLabel,
	readConnectionLog,
	type ConnectionEvent,
	type ConnectionLog
} from './opcuaConnectionLog';

const event = (over: Partial<ConnectionEvent> = {}): ConnectionEvent => ({
	at: 0,
	outcome: 'accepted',
	kind: 'anonymous_accepted',
	securityPolicy: 'None',
	securityMode: 'None',
	reason: null,
	apiKeyName: null,
	...over
});

const respond = (status: number, body: unknown) => {
	const mock = vi.fn<typeof fetch>(async () => new Response(JSON.stringify(body), { status }));
	vi.stubGlobal('fetch', mock);
	return mock;
};
afterEach(() => vi.unstubAllGlobals());

describe('表示', () => {
	it('結果と守り方を文で区別する', () => {
		expect((['accepted', 'rejected', 'unknown'] as const).map(outcomeLabel)).toEqual([
			'受け付けた',
			'断った',
			'結果不明'
		]);
		expect(protectionLabel(event())).toContain('平文');
		const securityPolicy = 'Basic256Sha256';
		expect(protectionLabel(event({ securityPolicy, securityMode: 'Sign' }))).toBe(
			'署名だけ・値は暗号化なし（Basic256Sha256）'
		);
		expect(protectionLabel(event({ securityPolicy, securityMode: 'SignAndEncrypt' }))).toBe(
			'暗号化（Basic256Sha256）'
		);
		expect(protectionLabel(event({ securityMode: 'New' }))).toContain('New');
	});

	it('種類と理由の符号をどれも文にし、知らない符号は符号も出す', () => {
		const kinds = [
			'anonymous_accepted',
			'anonymous_rejected',
			'user_accepted',
			'user_name_not_accepted'
		];
		const reasons = ['unknown_user', 'wrong_password', 'not_permitted', 'timed_out', 'internal'];
		const texts = [
			...kinds.map((kind) => detailLabel(event({ kind }))),
			...reasons.map((reason) => detailLabel(event({ kind: 'user_rejected', reason })))
		];
		expect(new Set(texts).size).toBe(texts.length);
		for (const text of texts) expect(text).not.toMatch(/_|不明|知らない/);
		expect(detailLabel(event({ kind: 'user_rejected', reason: 'other' }))).toContain('other');
		expect(detailLabel(event({ kind: 'other' }))).toContain('other');
	});

	it('照合に通ったキーの名前を出し、利用者名とキーのどちらを直すかを分ける', () => {
		expect(detailLabel(event({ kind: 'user_accepted', apiKeyName: 'line-1' }))).toContain(
			'「line-1」'
		);
		const rejected = (reason: string) => detailLabel(event({ kind: 'user_rejected', reason }));
		expect(rejected('unknown_user')).toContain('相手の利用者名を');
		expect(rejected('wrong_password')).toContain('相手のパスワードに');
		expect(rejected('not_permitted')).toContain('失効');
		for (const reason of ['timed_out', 'internal']) {
			expect(rejected(reason)).toContain('正しいかは分かりません');
		}
	});

	it('動いていないときと、接続が無かったときを分ける', () => {
		expect(emptyLogNote('running')).not.toContain('動いていない');
		for (const state of ['stopped', 'failed'] as const)
			expect(emptyLogNote(state)).toContain('動いていない');
		expect(emptyLogNote('starting')).toContain('起動の途中');
		expect(emptyLogNote('stopping')).toContain('止めている途中');
	});
});

describe('読み込み', () => {
	it('保存しない指定で読み、記録の形でない応答と断りは失敗にする', async () => {
		const log: ConnectionLog = { state: 'running', capacity: 256, events: [event()] };
		const mock = respond(200, log);
		expect(await readConnectionLog()).toEqual(log);
		expect(mock.mock.calls[0][0]).toBe('/api/opcua-connections');
		expect(mock.mock.calls[0][1]!.cache).toBe('no-store');
		respond(200, {});
		await expect(readConnectionLog()).rejects.toThrow('読めません');
		for (const bad of [
			null,
			{ ...event(), at: '0' },
			{ ...event(), at: 9e15 },
			{ ...event(), outcome: 1 },
			{ ...event(), kind: null },
			{ ...event(), securityPolicy: undefined },
			{ ...event(), securityMode: {} },
			{ ...event(), apiKeyName: 1 },
			{ ...event(), apiKeyName: undefined }
		]) {
			respond(200, { ...log, events: [event(), bad] });
			await expect(readConnectionLog()).rejects.toThrow('読めません');
		}
		respond(200, { ...log, state: undefined });
		await expect(readConnectionLog()).rejects.toThrow('読めません');
		respond(403, { kind: 'forbidden', message: '権限がありません' });
		await expect(readConnectionLog()).rejects.toThrow('権限がありません');
	});
});
