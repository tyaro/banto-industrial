/**
 * `tagWrite.ts`（#1280 PR2、管理画面からの手動書き込み）のユニットテスト。固定するのは
 * 設計 §7.2 の結果の分け方と、画面が出す文言の対応:
 *
 * - `uncertain`（502 `write_uncertain`）は「書けたか分からない」の注意を持ち、送り直さない。
 * - 409 `write_target_changed` は「何も送っていない・確認からやり直す」の種類になる。
 * - 書けない理由の語 → 文言、書き込みの口 → 表示名、数値の範囲、監査の絞り込み。
 * - 送信は `expectedTarget` を本文に載せ、ネットワーク失敗は「送っていない」と言わない。
 */
import { afterEach, describe, expect, it, vi } from 'vitest';

// `./setup` は読み込んだだけで接続を始めるので、使う定数だけを差し替える。
vi.mock('./setup', () => ({ CSRF_HEADER: { 'X-Banto-Client': 'banto' } }));
vi.mock('@banto/admin-core', async (importOriginal) => ({
	...(await importOriginal<typeof import('@banto/admin-core')>()),
	getAuthProvider: () => ({ getToken: () => null })
}));

import {
	changedTargetFields,
	channelLabel,
	checkNumberInput,
	checkStringLength,
	isTransientUnwritable,
	encodedByteLength,
	classifyWriteResponse,
	connectionSettingsEntries,
	destinationText,
	scalingText,
	fetchWriteTarget,
	operatorLabel,
	parseTagIdParam,
	postTagWrite,
	reasonText,
	UNCERTAIN_CAUTION_LINES,
	valueShapeChanged,
	type AdminWriteTarget,
	writeAuditFilters
} from './tagWrite';

afterEach(() => {
	vi.unstubAllGlobals();
});

describe('classifyWriteResponse（§7.2 の結果）', () => {
	it('200 ok は ok（監査 ID を持つ）', () => {
		expect(classifyWriteResponse(200, { result: 'ok', tagId: 1, auditId: 7 })).toEqual({
			kind: 'ok',
			auditId: 7,
			correlationId: undefined
		});
	});

	it('502 write_uncertain は uncertain（監査 ID つき）で、ok にならない', () => {
		const outcome = classifyWriteResponse(502, {
			error: 'write_uncertain',
			tagId: 1,
			auditId: 9,
			detail: 'timeout'
		});
		expect(outcome).toMatchObject({ kind: 'uncertain', auditId: 9, detail: 'timeout' });
	});

	it('uncertain の注意は「現在値は証拠にならない」「運用の手順で確かめる」「やり直さない」を含む', () => {
		const text = UNCERTAIN_CAUTION_LINES.join('\n');
		expect(text).toContain('現在値は書き込みの結果ではありません');
		expect(text).toContain('運用の手順で確かめて');
		expect(text).toContain('画面からやり直さないでください');
		expect(text).toContain('「結果不明」のまま');
	});

	it('502 write_failed は failed（機器に効いていない）', () => {
		expect(classifyWriteResponse(502, { error: 'write_failed', auditId: 3 })).toMatchObject({
			kind: 'failed',
			auditId: 3
		});
	});

	it('409 write_target_changed は target_changed（その他の 409 と分ける）', () => {
		expect(classifyWriteResponse(409, { error: 'write_target_changed', auditId: 4 })).toEqual({
			kind: 'target_changed',
			auditId: 4
		});
		expect(classifyWriteResponse(409, { error: 'tag_disabled' })).toMatchObject({
			kind: 'rejected',
			code: 'tag_disabled'
		});
	});

	it('429・503 は limited、403・422 は rejected', () => {
		expect(classifyWriteResponse(429, { error: 'rate_limited' })).toMatchObject({
			kind: 'limited',
			code: 'rate_limited'
		});
		expect(classifyWriteResponse(503, { error: 'writes_disabled' })).toMatchObject({
			kind: 'limited'
		});
		expect(classifyWriteResponse(503, { error: 'collection_not_running' })).toMatchObject({
			kind: 'limited'
		});
		expect(classifyWriteResponse(403, { error: 'api_key_cannot_use_admin_write' })).toMatchObject({
			kind: 'rejected'
		});
		expect(
			classifyWriteResponse(422, { error: 'value_out_of_range', detail: '範囲外: 70000' })
		).toMatchObject({ kind: 'rejected', code: 'value_out_of_range' });
	});
});

describe('postTagWrite / fetchWriteTarget（fetch を差し替え）', () => {
	it('expectedTarget と値を本文に載せて POST し、uncertain をそのまま返す（送り直さない）', async () => {
		const fetchMock = vi.fn(
			async () =>
				new Response(JSON.stringify({ error: 'write_uncertain', tagId: 5, auditId: 11 }), {
					status: 502
				})
		);
		vi.stubGlobal('fetch', fetchMock);
		const outcome = await postTagWrite(5, 12.5, 'abc123');
		expect(outcome).toMatchObject({ kind: 'uncertain', auditId: 11 });
		expect(fetchMock).toHaveBeenCalledTimes(1);
		const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit];
		expect(url).toBe('/api/tags/5/write');
		expect(JSON.parse(init.body as string)).toEqual({ v: 12.5, expectedTarget: 'abc123' });
	});

	it('ネットワーク失敗は network_error（送っていないとは言わない）', async () => {
		vi.stubGlobal(
			'fetch',
			vi.fn(async () => {
				throw new TypeError('failed');
			})
		);
		expect(await postTagWrite(1, true, 't')).toMatchObject({ kind: 'network_error' });
	});

	it.each([200, 409, 502])('本文が読めない %i は unknown（rejected にしない）', async (status) => {
		const res = new Response('{}', { status });
		vi.spyOn(res, 'json').mockRejectedValue(new SyntaxError('cut'));
		vi.stubGlobal(
			'fetch',
			vi.fn(async () => res)
		);
		expect(await postTagWrite(1, 1, 't')).toMatchObject({ kind: 'unknown' });
	});

	it('200 で本文が想定外なら unknown', () => {
		expect(classifyWriteResponse(200, { foo: 1 })).toMatchObject({ kind: 'unknown' });
		expect(classifyWriteResponse(200, null)).toMatchObject({ kind: 'unknown' });
	});

	it('送り先・スケールの表示', () => {
		expect(destinationText(null)).toContain('内部タグ');
		expect(destinationText('plc')).toBe('実機（PLC）');
		expect(destinationText('simulator')).toContain('シミュレータ');
		expect(scalingText(null)).toBe('なし');
		expect(scalingText({ rawLo: 0, rawHi: 4000, engLo: 0, engHi: 100 })).toBe(
			'生値 0〜4000 ↔ 工学値 0〜100'
		);
	});

	it('GET が 403 なら権限なしの理由、404 なら not_found', async () => {
		vi.stubGlobal(
			'fetch',
			vi.fn(async () => new Response('{}', { status: 403 }))
		);
		expect(await fetchWriteTarget(1)).toMatchObject({ kind: 'error', reason: 'no_permission' });
		vi.stubGlobal(
			'fetch',
			vi.fn(async () => new Response('{}', { status: 404 }))
		);
		expect(await fetchWriteTarget(1)).toMatchObject({ kind: 'error', reason: 'not_found' });
	});
});

describe('reasonText（書けない理由）', () => {
	it.each([
		['not_writable', '書き込み不可'],
		['computed_tag', '演算タグ'],
		['db_tag', 'DB タグ'],
		['tag_disabled', '無効'],
		['write_unsupported_protocol', '対応していません'],
		['writes_disabled', '停止'],
		['collection_not_running', '収集が止まって'],
		['settings_not_applied', '反映を待って'],
		['no_permission', '権限']
	])('%s の文言', (reason, fragment) => {
		expect(reasonText(reason)).toContain(fragment);
	});

	it('知らない語も語を添えて出す', () => {
		expect(reasonText('new_reason')).toContain('new_reason');
	});
});

describe('書き込みの口・操作者の表示名', () => {
	it('channel の表示名（api は経路不明）', () => {
		expect(channelLabel('api')).toBe('API（経路不明）');
		expect(channelLabel('admin_ui')).toBe('管理画面');
		expect(channelLabel('rest')).toBe('REST');
		expect(channelLabel('grpc')).toBe('gRPC');
		expect(channelLabel('mcp')).toBe('MCP');
		expect(channelLabel('x')).toBe('x');
	});

	it('操作者: 管理画面は利用者と認証の方式、API は鍵の名前', () => {
		expect(
			operatorLabel({
				actorUsername: 'admin',
				actorKind: 'grant:localAdmin',
				apiKeyNameSnapshot: null
			})
		).toBe('admin（grant（localAdmin））');
		expect(
			operatorLabel({ actorUsername: 'alice', actorKind: 'account', apiKeyNameSnapshot: null })
		).toBe('alice（ログイン）');
		expect(
			operatorLabel({ actorUsername: null, actorKind: null, apiKeyNameSnapshot: 'scada' })
		).toBe('APIキー: scada');
		expect(operatorLabel({ actorUsername: null, actorKind: null, apiKeyNameSnapshot: null })).toBe(
			'—'
		);
	});
});

describe('checkNumberInput（送る前の範囲の確認）', () => {
	it('整数型の範囲と整数であること', () => {
		expect(checkNumberInput('65535', 'u16', null)).toBeNull();
		expect(checkNumberInput('65536', 'u16', null)).toContain('範囲外');
		expect(checkNumberInput('-1', 'u16', null)).toContain('範囲外');
		expect(checkNumberInput('1.5', 'i16', null)).toContain('整数');
		expect(checkNumberInput('', 'i16', null)).toContain('入力');
		expect(checkNumberInput('abc', 'f32', null)).toContain('数値');
		expect(checkNumberInput('1.5', 'f32', null)).toBeNull();
	});

	it('スケーリングありは生値に直して範囲を見る', () => {
		const scaling = { rawLo: 0, rawHi: 1000, engLo: 0, engHi: 100 };
		expect(checkNumberInput('100', 'u16', scaling)).toBeNull();
		expect(checkNumberInput('7000', 'u16', scaling)).toContain('範囲外');
	});
});

describe('/write-audit の絞り込み', () => {
	it('tagId の読み取りは正の整数だけ', () => {
		expect(parseTagIdParam('12')).toBe(12);
		expect(parseTagIdParam('0')).toBeNull();
		expect(parseTagIdParam('x')).toBeNull();
		expect(parseTagIdParam(null)).toBeNull();
	});

	it('結果とタグ ID の絞り込みを作る', () => {
		expect(writeAuditFilters('', null)).toEqual([]);
		expect(writeAuditFilters('uncertain', 5)).toEqual([
			{ field: 'result', op: 'eq', value: 'uncertain' },
			{ field: 'tagId', op: 'eq', value: 5 }
		]);
	});
	it('利用者 UID を完全一致で併用し、UID だけを解除できる', () => {
		const existing = writeAuditFilters('ok', 5);
		expect(writeAuditFilters('ok', 5, 'AbC123')).toEqual([
			...existing,
			{ field: 'actorUid', op: 'eq', value: 'AbC123' }
		]);
		expect(writeAuditFilters('ok', 5, '')).toEqual(existing);
	});
});

describe('5xx は「送っていない」と言わない', () => {
	it('500 internal は unknown（監査 ID を保つ）', () => {
		expect(classifyWriteResponse(500, { error: 'internal', auditId: 9 })).toEqual({
			kind: 'unknown',
			message:
				'サーバーの内部エラーです。書き込まれたかどうか分かりません。監査の履歴で確かめてください。',
			auditId: 9
		});
	});
	it('本文なしの 500・502 その他も unknown、503 は limited のまま', () => {
		expect(classifyWriteResponse(500, null).kind).toBe('unknown');
		expect(classifyWriteResponse(502, { error: 'bad_gateway' }).kind).toBe('unknown');
		expect(classifyWriteResponse(503, { error: 'writes_disabled' }).kind).toBe('limited');
	});
});

describe('valueShapeChanged', () => {
	const base = {
		dataType: 'Int16',
		scaling: { rawLo: 0, rawHi: 100, engLo: 0, engHi: 10 },
		stringLength: null,
		stringEncoding: 'ascii'
	} as unknown as AdminWriteTarget;
	const mk = (o: Record<string, unknown>) => ({ ...base, ...o }) as AdminWriteTarget;
	it('同じなら false（スケールは深く比べる）', () => {
		expect(valueShapeChanged(base, mk({ scaling: { ...base.scaling! }, address: 'D2' }))).toBe(
			false
		);
	});
	it('型・スケール・長さ・符号化の違いは true', () => {
		expect(valueShapeChanged(base, mk({ dataType: 'Int32' }))).toBe(true);
		expect(valueShapeChanged(base, mk({ scaling: null }))).toBe(true);
		expect(valueShapeChanged(base, mk({ scaling: { ...base.scaling!, engHi: 20 } }))).toBe(true);
		expect(valueShapeChanged(base, mk({ stringLength: 8 }))).toBe(true);
		expect(valueShapeChanged(base, mk({ stringEncoding: 'utf16' }))).toBe(true);
	});
});

describe('connectionSettingsEntries / changedTargetFields', () => {
	const base = (over: Partial<AdminWriteTarget> = {}): AdminWriteTarget =>
		({
			tagId: 1,
			tag: 't',
			writable: true,
			target: 'x',
			destination: 'plc',
			connection: {
				id: 1,
				name: 'c',
				protocol: 'modbus',
				host: 'h',
				port: 502,
				settings: { unit_id: 1, opts: { a: 1 } }
			},
			address: '40001',
			dataType: 'u16',
			tagKind: 'physical',
			scaling: null,
			stringLength: null,
			stringEncoding: '',
			unit: null,
			...over
		}) as AdminWriteTarget;

	it('キー順で並べ、入れ子は JSON にする', () => {
		expect(connectionSettingsEntries({ unit_id: 1, a: 'x', opts: { b: 2 } })).toEqual([
			{ key: 'a', value: 'x' },
			{ key: 'opts', value: '{"b":2}' },
			{ key: 'unit_id', value: '1' }
		]);
		expect(connectionSettingsEntries(null)).toEqual([]);
	});

	it('違いがなければ空', () => {
		expect(changedTargetFields(base(), base())).toEqual([]);
	});

	it('unit_id・番地・ホスト・送り先の違いを返す', () => {
		const b = base({
			address: '40002',
			destination: 'simulator',
			connection: {
				id: 1,
				name: 'c',
				protocol: 'modbus',
				host: 'h2',
				port: 502,
				settings: { unit_id: 2, opts: { a: 1 } }
			}
		});
		expect(changedTargetFields(base(), b)).toEqual(['ホスト', 'unit_id', '番地', '送り先']);
	});
});

describe('文字列の長さ（バイト）', () => {
	it('UTF-8・ASCII だけ数え、ほかの符号化は null', () => {
		expect(encodedByteLength('あa', 'utf8')).toBe(4);
		expect(encodedByteLength('abc', 'ascii')).toBe(3);
		expect(encodedByteLength('あ', 'shift_jis')).toBeNull();
	});

	it('stringLength はワード数なので上限は 2 倍のバイト', () => {
		expect(checkStringLength('abcd', 2, 'utf8')).toBe('');
		expect(checkStringLength('abcde', 2, 'utf8')).toContain('最大 4 バイト');
		expect(checkStringLength('あい', 2, 'utf8')).toContain('6 バイト');
		expect(checkStringLength('あいうえお', 2, 'shift_jis')).toBe('');
		expect(checkStringLength('abcdefgh', null, 'utf8')).toBe('');
	});
});

describe('fetchWriteTarget の本文の読み取り失敗', () => {
	afterEach(() => vi.unstubAllGlobals());
	it('200 でも json() が失敗したら network の誤りにする', async () => {
		vi.stubGlobal(
			'fetch',
			vi.fn(async () => ({
				ok: true,
				status: 200,
				statusText: 'OK',
				json: async () => {
					throw new SyntaxError('truncated');
				}
			}))
		);
		expect(await fetchWriteTarget(1)).toMatchObject({ kind: 'error', reason: 'network' });
	});
});

describe('isTransientUnwritable', () => {
	const base = { writable: false } as AdminWriteTarget;
	it('待てば書けるようになる理由だけ当たる', () => {
		for (const reason of ['collection_not_running', 'writes_disabled', 'settings_not_applied']) {
			expect(isTransientUnwritable({ ...base, reason })).toBe(true);
		}
	});
	it('恒久的な理由・書けるもの・null は当たらない', () => {
		for (const reason of ['not_writable', 'computed_tag', 'db_tag', 'tag_disabled', undefined]) {
			expect(isTransientUnwritable({ ...base, reason })).toBe(false);
		}
		expect(isTransientUnwritable({ ...base, writable: true, reason: 'writes_disabled' })).toBe(
			false
		);
		expect(isTransientUnwritable(null)).toBe(false);
	});
});
