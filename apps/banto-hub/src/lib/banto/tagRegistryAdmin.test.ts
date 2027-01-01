/**
 * 監査③（2026-08-12）是正のユニットテスト: `httpRequest`（`tagRegistryAdmin.ts`）
 * が 202 Accepted + `{ queued: true, ... }`（`queue_pending_registry_change`
 * の応答、収集稼働中に mutating エンドポイントを叩いたときに返る）を
 * `QueuedWhileRunningError` として弾き、`PlcConnection`/`Tag` 型として
 * 素通ししないことを固定する。
 *
 * **vitest 制約の回避について**（`apiKeysAdmin.test.ts` の doc comment 参照）:
 * `tagRegistryAdmin.ts` は `@banto/admin-core`（Svelte 5 rune を使う
 * `.svelte.ts` を推移的に import する）と `./setup`（`$lib/toast.svelte` を
 * import する）をトップレベルで import しており、そのままではこのリポジトリ
 * の最小 vitest 構成（`@sveltejs/vite-plugin-svelte` 無し、`$lib` エイリアス
 * 無し）で `ReferenceError: $state is not defined` / `Cannot find module
 * '$lib/toast.svelte'` になる。だが `@banto/admin-core` の値としての利用
 * 箇所は `getAuthProvider`/`ProviderError` の2つだけ、`./setup` は
 * `CSRF_HEADER` 定数だけなので、`vi.mock` でこの2モジュールを軽量な
 * フェイクに差し替えれば実モジュール（`$state`/`$lib` 依存の副作用）を
 * 一切評価せずに `tagRegistryAdmin.ts` 本体（`httpRequest` を含む）を
 * そのままロード・テストできる。`httpRequest` を抽出/リファクタしてまで
 * テスト可能にする必要はなかった。
 *
 * T19 S2-c2（UX-40）追記: `httpRequest` は変更系リクエストの直前で
 * `./deferredDelete.svelte`（同じく `$state` を使う `.svelte.ts`）の
 * `deferredDelete.flush()` を呼ぶようになった。同じ理由でこれも `vi.mock`
 * する - フェイクは `flush` の呼び出し回数を記録するだけの spy にして、
 * 下の「GET では呼ばない/非GETでは呼ぶ」テストで検証する。
 */
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { ConfigPackageRegistryError } from './configPackageRegistry';

vi.mock('@banto/admin-core', () => ({
	getAuthProvider: () => ({ getToken: () => null }),
	ProviderError: class ProviderError extends Error {
		body: unknown;
		constructor(body: unknown) {
			super(
				typeof body === 'object' && body !== null && 'message' in body
					? String((body as { message: unknown }).message)
					: 'provider error'
			);
			this.name = 'ProviderError';
			this.body = body;
		}
	}
}));

vi.mock('./setup', () => ({
	CSRF_HEADER: { 'X-Banto-Client': 'banto' }
}));

const { deferredDeleteFlush } = vi.hoisted(() => ({ deferredDeleteFlush: vi.fn(async () => {}) }));
vi.mock('./deferredDelete.svelte', () => ({
	deferredDelete: { flush: deferredDeleteFlush }
}));

import {
	createPlcConnection,
	testUnsavedPostgresConnection,
	testSavedPlcConnection,
	updatePlcConnection,
	createTag,
	createTagsBatch,
	importConfigPackageRegistry,
	updateTag,
	updateTagsBatch,
	tagSaveConflictMessage,
	isTagRevisionConflictError,
	listTagsPaged,
	listTagGroupCounts,
	parseTagAddresses,
	getTagPresence,
	TAG_PRESENCE_TIMEOUT_MS,
	isQueuedWhileRunningError,
	QueuedWhileRunningError,
	type PlcConnection,
	type PlcConnectionInput,
	type Tag,
	type TagInput,
	type BatchTagUpdateRow
} from './tagRegistryAdmin';

const connectionInput: PlcConnectionInput = {
	name: 'plc1',
	protocol: 'modbus-tcp',
	enabled: true,
	simulation: false,
	settings: {}
};

const connectionResource: PlcConnection = {
	id: 1,
	...connectionInput
};

const tagInput: TagInput = {
	name: 'tag1',
	collectionGroupId: 1,
	address: 'D3000',
	dataType: 'i16',
	decimals: 0,
	enabled: true
};

const tagResource: Tag = {
	id: 1,
	name: 'tag1',
	comment: '',
	collectionGroupId: 1,
	address: 'D3000',
	dataType: 'i16',
	stringLength: null,
	stringEncoding: 'utf8',
	rawLo: null,
	rawHi: null,
	engLo: null,
	engHi: null,
	unit: null,
	decimals: 0,
	enabled: true,
	writable: false,
	readOnlyMark: false,
	notWritableReason: 'group',
	writeKind: 'normal',
	tagKind: 'plc',
	expression: null,
	retain: false,
	revision: 1
};

function mockFetchOnce(response: { status: number; ok: boolean; body: unknown }): void {
	vi.stubGlobal(
		'fetch',
		vi.fn(async () => ({
			ok: response.ok,
			status: response.status,
			statusText: 'irrelevant',
			json: async () => response.body
		}))
	);
}

const queuedBody = {
	queued: true,
	message: 'テスト中は収集稼働中のためキューに投入しました',
	pending: { kind: 'create', resource: 'plc_connection' },
	status: { state: 'running' }
};

afterEach(() => {
	vi.unstubAllGlobals();
});

describe('getTagPresence の期限（#1282 P2）', () => {
	afterEach(() => {
		vi.useRealTimers();
	});

	it('返らない照会は期限（5 秒）で中断され、reject（不明）になる', async () => {
		vi.useFakeTimers();
		vi.stubGlobal(
			'fetch',
			vi.fn(
				(_path: string, init?: RequestInit) =>
					new Promise((_resolve, reject) => {
						init?.signal?.addEventListener('abort', () => reject(new DOMException('aborted')));
					})
			)
		);
		let outcome: 'pending' | 'rejected' | 'resolved' = 'pending';
		const promise = getTagPresence(7).then(
			() => (outcome = 'resolved'),
			() => (outcome = 'rejected')
		);
		await vi.advanceTimersByTimeAsync(TAG_PRESENCE_TIMEOUT_MS - 1);
		expect(outcome).toBe('pending');
		await vi.advanceTimersByTimeAsync(1);
		await promise;
		expect(outcome).toBe('rejected');
	});
});

describe('httpRequest の 202 (queued while running) 処理', () => {
	it('createPlcConnection は 202 queued 応答を QueuedWhileRunningError として reject する（PlcConnection として resolve しない）', async () => {
		mockFetchOnce({ status: 202, ok: true, body: queuedBody });
		await expect(createPlcConnection(connectionInput)).rejects.toSatisfy((err: unknown) => {
			expect(isQueuedWhileRunningError(err)).toBe(true);
			expect(err).toBeInstanceOf(QueuedWhileRunningError);
			expect((err as QueuedWhileRunningError).name).toBe('QueuedWhileRunningError');
			expect((err as Error).message).toBe(queuedBody.message);
			return true;
		});
	});

	it('updatePlcConnection も同様に QueuedWhileRunningError で reject する', async () => {
		mockFetchOnce({ status: 202, ok: true, body: queuedBody });
		await expect(updatePlcConnection(1, connectionInput)).rejects.toSatisfy((err: unknown) => {
			expect(isQueuedWhileRunningError(err)).toBe(true);
			return true;
		});
	});

	it('createTag も同様に QueuedWhileRunningError で reject する', async () => {
		mockFetchOnce({ status: 202, ok: true, body: queuedBody });
		await expect(createTag(tagInput, 'abc')).rejects.toSatisfy((err: unknown) => {
			expect(isQueuedWhileRunningError(err)).toBe(true);
			return true;
		});
	});

	it('T18-3b: updateTagsBatch も同様に QueuedWhileRunningError で reject する', async () => {
		mockFetchOnce({ status: 202, ok: true, body: queuedBody });
		const rows: BatchTagUpdateRow[] = [{ id: 1, expectedRevision: 1, ...tagInput }];
		await expect(updateTagsBatch(rows, false, 'abc')).rejects.toSatisfy((err: unknown) => {
			expect(isQueuedWhileRunningError(err)).toBe(true);
			return true;
		});
	});

	it('202 だが queued shape に合致しない body は ProviderError にフォールバックする（isQueuedWhileRunningError は false）', async () => {
		mockFetchOnce({ status: 202, ok: true, body: { unexpected: 'shape' } });
		await expect(createPlcConnection(connectionInput)).rejects.toSatisfy((err: unknown) => {
			expect(isQueuedWhileRunningError(err)).toBe(false);
			return true;
		});
	});
});

describe('httpRequest の通常成功パス（200/201）は 202 分岐追加の影響を受けない（回帰ガード）', () => {
	it('createPlcConnection は 201 で実体の PlcConnection を resolve する', async () => {
		mockFetchOnce({ status: 201, ok: true, body: connectionResource });
		const result = await createPlcConnection(connectionInput);
		expect(result).toEqual(connectionResource);
	});

	it('createTag は 200 で実体の Tag を resolve する', async () => {
		mockFetchOnce({ status: 200, ok: true, body: tagResource });
		const result = await createTag(tagInput, 'abc');
		expect(result).toEqual(tagResource);
	});

	it('T18-3b: updateTagsBatch は 200 で BatchTagsUpdateResult を resolve する', async () => {
		const batchResult = {
			ok: true,
			dryRun: false,
			count: 1,
			errors: [],
			tags: [tagResource]
		};
		mockFetchOnce({ status: 200, ok: true, body: batchResult });
		const rows: BatchTagUpdateRow[] = [{ id: 1, expectedRevision: 1, ...tagInput }];
		const result = await updateTagsBatch(rows, false, 'abc');
		expect(result).toEqual(batchResult);
	});
});

describe('T18-5a 第2段（docs/hub/banto-hub-t18-design.md §4 決定6）: listTagsPaged / listTagGroupCounts の配線', () => {
	it('listTagsPaged は POST /api/tags/list に params をそのまま渡し ListResult<Tag> を resolve する', async () => {
		const listResult = { rows: [tagResource], totalCount: 1 };
		mockFetchOnce({ status: 200, ok: true, body: listResult });
		const params = {
			filters: [{ field: 'enabled', op: 'eq' as const, value: true }],
			sort: [],
			pagination: { offset: 0, limit: 50 }
		};

		const result = await listTagsPaged(params);

		expect(result).toEqual(listResult);
		const mockedFetch = fetch as unknown as ReturnType<typeof vi.fn>;
		const [url, init] = mockedFetch.mock.calls[0] as [string, RequestInit];
		expect(url).toBe('/api/tags/list');
		expect(init.method).toBe('POST');
		expect(JSON.parse(init.body as string)).toEqual(params);
	});

	it('listTagGroupCounts は GET /api/tags/group-counts で GroupTagCount[] を resolve する', async () => {
		const counts = [
			{ collectionGroupId: 1, tagCount: 3 },
			{ collectionGroupId: 2, tagCount: 1 }
		];
		mockFetchOnce({ status: 200, ok: true, body: counts });

		const result = await listTagGroupCounts();

		expect(result).toEqual(counts);
		const mockedFetch = fetch as unknown as ReturnType<typeof vi.fn>;
		const [url, init] = mockedFetch.mock.calls[0] as [string, RequestInit];
		expect(url).toBe('/api/tags/group-counts');
		expect(init.method).toBe('GET');
	});
});

describe('T19 S2-c2（UX-40、docs/hub/banto-hub-t19-design.md §3.10）: httpRequest の deferredDelete.flush() フック', () => {
	beforeEach(() => {
		deferredDeleteFlush.mockClear();
	});

	it('GET では flush() を呼ばない（listTagGroupCounts）', async () => {
		mockFetchOnce({ status: 200, ok: true, body: [] });
		await listTagGroupCounts();
		expect(deferredDeleteFlush).not.toHaveBeenCalled();
	});

	it('POST（変更系）では fetch の前に flush() を呼ぶ（createTag）', async () => {
		mockFetchOnce({ status: 200, ok: true, body: tagResource });
		await createTag(tagInput, 'abc');
		expect(deferredDeleteFlush).toHaveBeenCalledTimes(1);
	});

	it('PUT（変更系）でも flush() を呼ぶ（updatePlcConnection）', async () => {
		mockFetchOnce({ status: 200, ok: true, body: connectionResource });
		await updatePlcConnection(1, connectionInput);
		expect(deferredDeleteFlush).toHaveBeenCalledTimes(1);
	});

	it('R2b-2d: 副作用の無い読み取りの POST（parseTagAddresses）は flush() を呼ばない', async () => {
		const items = [{ ok: true, canonical: '400001', area: 'holding_register', writableArea: true }];
		mockFetchOnce({ status: 200, ok: true, body: { items } });

		const result = await parseTagAddresses(3, [
			{ tagKind: 'plc', address: '40001', dataType: 'u16' }
		]);

		expect(result).toEqual(items);
		expect(deferredDeleteFlush).not.toHaveBeenCalled();
		const mockedFetch = fetch as unknown as ReturnType<typeof vi.fn>;
		const [url, init] = mockedFetch.mock.calls[0] as [string, RequestInit];
		expect(url).toBe('/api/tags/parse-addresses');
		expect(init.method).toBe('POST');
		expect(JSON.parse(init.body as string)).toEqual({
			connectionId: 3,
			items: [{ tagKind: 'plc', address: '40001', dataType: 'u16' }]
		});
	});
});

describe('#341 レビュー対応2: httpRequest の 500 live_reconfigure_failed 処理', () => {
	const liveApplyFailedBody = {
		error: 'live_reconfigure_failed',
		message:
			'変更は保存しましたが、実行構成への反映に失敗しました: テスト用の理由（変更は保存済みです。次の構成変更、収集の停止→開始、または POST /api/collection/reapply で再反映できます）'
	};

	it('タグ作成: サーバーの message をそのまま見せる（「500 Internal Server Error」にしない）', async () => {
		mockFetchOnce({ status: 500, ok: false, body: liveApplyFailedBody });
		await expect(createTag(tagInput, 'abc')).rejects.toThrow(/変更は保存しました/);
	});

	it('タグ作成: 再反映の案内が文言に残る（保存済みなので同じ操作をやり直させない）', async () => {
		mockFetchOnce({ status: 500, ok: false, body: liveApplyFailedBody });
		await expect(createTag(tagInput, 'abc')).rejects.toThrow(/POST \/api\/collection\/reapply/);
	});

	it('接続更新（PUT）でも同じ扱いになる', async () => {
		mockFetchOnce({ status: 500, ok: false, body: liveApplyFailedBody });
		await expect(updatePlcConnection(1, connectionInput)).rejects.toThrow(/変更は保存しました/);
	});

	it('一括更新（batch）でも同じ扱いになる', async () => {
		mockFetchOnce({ status: 500, ok: false, body: liveApplyFailedBody });
		const rows: BatchTagUpdateRow[] = [
			{
				id: 1,
				name: 'tag1',
				collectionGroupId: 1,
				address: 'D3000',
				dataType: 'i16',
				decimals: 0,
				enabled: false
			}
		];
		await expect(updateTagsBatch(rows, false, 'abc')).rejects.toThrow(/変更は保存しました/);
	});

	it('無関係な 500 は従来どおりの汎用エラーのまま（回帰ガード）', async () => {
		mockFetchOnce({ status: 500, ok: false, body: { kind: 'storage', message: 'disk full' } });
		await expect(createTag(tagInput, 'abc')).rejects.toThrow(/disk full/);
	});
});

describe('PostgreSQL connection tests (#1010)', () => {
	beforeEach(() => {
		deferredDeleteFlush.mockClear();
	});
	it('tests current settings once without creating a connection or referencing a saved secret', async () => {
		mockFetchOnce({ status: 200, ok: true, body: { ok: true, elapsedMs: 5, error: null } });
		const settings = {
			host: '127.0.0.1',
			port: 5432,
			database: 'plant',
			username: 'reader',
			password: 'ephemeral'
		};
		expect(await testUnsavedPostgresConnection(settings)).toEqual({ ok: true });
		expect(fetch).toHaveBeenCalledTimes(1);
		expect(deferredDeleteFlush).not.toHaveBeenCalled();
		expect(fetch).toHaveBeenCalledWith(
			'/api/plc-connections/test',
			expect.objectContaining({
				method: 'POST',
				body: JSON.stringify({ protocol: 'postgres', simulation: false, settings })
			})
		);
	});
	it('shows a normal failed probe response as its DB error text', async () => {
		mockFetchOnce({
			status: 200,
			ok: true,
			body: { ok: false, elapsedMs: 5, error: { kind: 'protocol', message: '接続できません' } }
		});
		expect(await testUnsavedPostgresConnection({})).toEqual({ ok: false, error: '接続できません' });
	});
	it('retains the saved-id endpoint and version response', async () => {
		mockFetchOnce({ status: 200, ok: true, body: { ok: true, serverVersion: 'PostgreSQL 16' } });
		expect(await testSavedPlcConnection(12)).toEqual({ ok: true, serverVersion: 'PostgreSQL 16' });
		expect(deferredDeleteFlush).not.toHaveBeenCalled();
		expect(fetch).toHaveBeenCalledWith(
			'/api/plc-connections/12/test',
			expect.objectContaining({ method: 'POST' })
		);
	});
});

describe('構成パッケージの接続・グループ・タグの取り込み（docs/hub/hub-access-simplification-design.md §5.9）', () => {
	const input = { plcConnections: [], collectionGroups: [], tags: [] };
	const failed = async (response: Parameters<typeof mockFetchOnce>[0]) => {
		mockFetchOnce(response);
		return importConfigPackageRegistry(input, false, 'abc').catch((e: unknown) => e);
	};

	it('dry run はヘッダを付けず、保存は確認の値をヘッダで送る', async () => {
		mockFetchOnce({ status: 200, ok: true, body: { ok: true } });
		await importConfigPackageRegistry(input, true);
		await importConfigPackageRegistry(input, false, 'abc');
		const { calls } = vi.mocked(fetch).mock;
		const name = 'X-Banto-Expected-Write-Permission';
		expect(calls.map(([path]) => path)).toEqual(Array(2).fill('/api/config-package/registry'));
		expect(calls.map(([, init]) => JSON.parse(init!.body as string))).toEqual([
			{ dryRun: true, ...input },
			{ dryRun: false, ...input }
		]);
		expect(calls.map(([, init]) => (init!.headers as Record<string, string>)[name])).toEqual([
			undefined,
			'abc'
		]);
	});

	it('dry run は flush() を呼ばない（タグ削除の取り消し猶予を確定させない）', async () => {
		deferredDeleteFlush.mockClear();
		mockFetchOnce({ status: 200, ok: true, body: { ok: true } });
		await importConfigPackageRegistry(input, true);
		expect(fetch).toHaveBeenCalledTimes(1);
		expect(deferredDeleteFlush).not.toHaveBeenCalled();
	});

	it('保存は、fetch の前に flush() を 1 回呼ぶ', async () => {
		deferredDeleteFlush.mockClear();
		mockFetchOnce({ status: 200, ok: true, body: { ok: true } });
		await importConfigPackageRegistry(input, false, 'abc');
		expect(deferredDeleteFlush).toHaveBeenCalledTimes(1);
		expect(fetch).toHaveBeenCalledTimes(1);
		expect(deferredDeleteFlush.mock.invocationCallOrder[0]).toBeLessThan(
			vi.mocked(fetch).mock.invocationCallOrder[0]
		);
	});

	it.each([
		[409, { kind: 'conflict', message: '変わりました' }, 'changed', '変わりました'],
		[409, { error: 'collection_running', message: '収集中です' }, 'refused', '収集中です'],
		[428, { error: 'confirmation_required', message: '確認して' }, 'refused', '確認して'],
		[
			500,
			{ error: 'live_reconfigure_failed', message: '反映に失敗' },
			'savedNotApplied',
			'反映に失敗'
		]
	])('%i %j は、保存されたかが分かる失敗にする', async (status, body, reason, message) => {
		const err = await failed({ status, ok: false, body });
		expect(err).toBeInstanceOf(ConfigPackageRegistryError);
		expect(err).toMatchObject({ reason, message: expect.stringContaining(message) });
	});

	it('413（本文は JSON でない）は、大きすぎると伝える', async () => {
		const json = async () => JSON.parse('length limit exceeded') as unknown;
		vi.stubGlobal(
			'fetch',
			vi.fn(async () => ({ ok: false, status: 413, statusText: 'x', json }))
		);
		const err = await importConfigPackageRegistry(input, true).catch((e: unknown) => e);
		expect(err).toMatchObject({
			reason: 'refused',
			message: '構成パッケージが大きすぎます（16 MiB まで）'
		});
	});

	it('16 MiB を超える本文は、送らずに断る（日本語はバイトで数える）', async () => {
		mockFetchOnce({ status: 200, ok: true, body: { ok: true } });
		const tag = { name: 'あ'.repeat(6 * 1024 * 1024) } as (typeof input.tags)[number];
		await expect(importConfigPackageRegistry({ ...input, tags: [tag] }, true)).rejects.toThrow(
			'16 MiB'
		);
		expect(fetch).not.toHaveBeenCalled();
	});

	it('ほかの 500 は、保存されたかが分かる失敗にしない', async () => {
		const err = await failed({ status: 500, ok: false, body: { kind: 'storage', message: 'x' } });
		expect(err).toBeInstanceOf(Error);
		expect(err).not.toBeInstanceOf(ConfigPackageRegistryError);
	});
});

describe('タグの保存に付ける確認の値（docs/hub/hub-access-simplification-design.md §5.8）', () => {
	const row: BatchTagUpdateRow = { ...tagInput, id: 1 };
	const saves: [string, (confirmation: string) => Promise<unknown>][] = [
		['createTag', (c) => createTag(tagInput, c)],
		['updateTag', (c) => updateTag(1, tagInput, c)],
		['createTagsBatch', (c) => createTagsBatch([tagInput], false, c)],
		['updateTagsBatch', (c) => updateTagsBatch([row], false, c)]
	];
	const sentHeader = () =>
		(vi.mocked(fetch).mock.calls[0][1]!.headers as Record<string, string>)[
			'X-Banto-Expected-Write-Permission'
		];

	it.each(saves)('%s は渡された値をヘッダで送る', async (_, save) => {
		mockFetchOnce({ status: 200, ok: true, body: {} });
		await save('abc');
		expect(sentHeader()).toBe('abc');
	});

	it.each(saves)('%s の 409（conflict）はサーバーの文を取り出せる', async (_, save) => {
		mockFetchOnce({ status: 409, ok: false, body: { kind: 'conflict', message: '変わりました' } });
		const err = await save('abc').catch((e: unknown) => e);
		expect(tagSaveConflictMessage(err)).toBe('変わりました');
		expect(isTagRevisionConflictError(err)).toBe(false);
	});

	it('タグの版の食い違い・ほかの失敗とは区別する', async () => {
		mockFetchOnce({
			status: 409,
			ok: false,
			body: { error: 'tag_revision_conflict', message: '先に更新', tag: tagResource }
		});
		const revision = await updateTag(1, tagInput, 'abc').catch((e: unknown) => e);
		expect(isTagRevisionConflictError(revision)).toBe(true);
		expect(tagSaveConflictMessage(revision)).toBeNull();
		mockFetchOnce({ status: 422, ok: false, body: { kind: 'validation', field_errors: [] } });
		const invalid = await createTag(tagInput, 'abc').catch((e: unknown) => e);
		expect(tagSaveConflictMessage(invalid)).toBeNull();
	});
});
