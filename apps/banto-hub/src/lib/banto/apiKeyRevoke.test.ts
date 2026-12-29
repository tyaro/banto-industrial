import { afterEach, describe, expect, it, vi } from 'vitest';

// `./setup` は読み込んだだけで接続を始めるので、使う定数だけを差し替える。
vi.mock('./setup', () => ({ CSRF_HEADER: { 'X-Banto-Client': 'banto' } }));
vi.mock('@banto/admin-core', async (importOriginal) => ({
	...(await importOriginal<typeof import('@banto/admin-core')>()),
	getAuthProvider: () => ({ getToken: () => null })
}));

import { keyConfirm, revokedNotice, revokeFailedNotice } from './apiKeyRevoke';
import { revokeApiKey } from './apiKeysAdmin';
import type { CertificateRestart } from './opcuaCertificatesAdmin';

afterEach(() => vi.unstubAllGlobals());

const key = { id: 7, name: 'line-1', prefix: 'abcd' };

describe('確認の文', () => {
	it('失効は OPC UA の全部の接続が切れうることを、削除は残るものを示す', () => {
		const revoke = keyConfirm({ kind: 'revoke', key });
		expect(revoke.title).toContain('line-1');
		expect(revoke.message).toContain('OPC UA の全部の接続がいったん切れます');
		const remove = keyConfirm({ kind: 'delete', key });
		expect(remove.message).toContain('line-1（abcd）');
		expect(remove.message).toContain('通常は、失効したときに OPC UA の接続は切れています');
		expect(remove.message).toContain(
			'まだ切れていなかった場合は、削除したときに OPC UA の全部の接続がいったん切れます'
		);
		expect(remove.message).toContain('削除の結果には切断の結果が出ないので');
		expect(remove.message).toContain('「設定 → 接続」の OPC UA の状態と監査ログで確かめてください');
	});

	it('削除の文は失効の文と別の文である', () => {
		const revoke = keyConfirm({ kind: 'revoke', key });
		const remove = keyConfirm({ kind: 'delete', key });
		expect(remove.title).not.toBe(revoke.title);
		expect(remove.message).not.toBe(revoke.message);
		expect(remove.confirmLabel).toBe('削除する');
	});
});

describe('失効の結果', () => {
	const notice = (result: string, error: string | null = null) => {
		const made = revokedNotice('line-1', { result, error } as CertificateRestart)!;
		return { tone: made.tone, text: made.lines.join('\n') };
	};

	it('OPC UA に影響が無いか、項目の無い古い Hub なら、何も足さない', () => {
		expect(revokedNotice('line-1', null)).toBeNull();
		expect(revokedNotice('line-1', undefined)).toBeNull();
	});

	it('起動し直せたら、切れたことと、つなぎ直しを受け付けていること', () => {
		const { tone, text } = notice('running');
		expect(tone).toBe('ok');
		expect(text).toContain('すべて切れています');
		expect(text).toContain('つなぎ直しは受け付けています');
	});

	it('起動に失敗したら、失効は済んだことと、止まったままの理由と直し方', () => {
		const { tone, text } = notice('failed', 'ポートが使用中');
		expect(tone).toBe('error');
		expect(text).toContain('失効は済みましたが、OPC UA は止まったまま');
		expect(text).toContain('ポートが使用中');
		expect(text).toContain('「設定 → 接続」の OPC UA の設定をもう一度保存');
	});

	it.each(['starting', 'superseded', 'later'])('%s では、切れたと書かない', (result) => {
		const { tone, text } = notice(result);
		expect(tone).toBe('warn');
		expect(text).toContain('line-1 を失効しました');
		expect(text).not.toContain('切れています');
		expect(text).toContain('まだ確かめていません');
		expect(text).toContain('「設定 → 接続」');
	});

	it('応答が得られないときは、失効していないと言い切らない', () => {
		const { tone, lines } = revokeFailedNotice('line-1', 'サーバーに接続できません');
		expect(tone).toBe('error');
		expect(lines.join()).toContain('確認できませんでした');
		expect(lines.join()).toContain('一覧の状態');
	});

	it('失効の応答から opcuaRestart を読む', async () => {
		const opcuaRestart = { result: 'running', error: null };
		const fetchMock = vi.fn(async () => new Response(JSON.stringify({ id: 7, opcuaRestart })));
		vi.stubGlobal('fetch', fetchMock);
		expect((await revokeApiKey(7)).opcuaRestart).toEqual(opcuaRestart);
		expect(fetchMock).toHaveBeenCalledWith(
			'/api/api-keys/7/revoke',
			expect.objectContaining({ method: 'POST' })
		);
	});
});
