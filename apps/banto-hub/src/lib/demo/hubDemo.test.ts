import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { DemoSocketConnection } from '@banto-industrial/demo-backend';
import { publicationExpectation, routeState, stopMessage } from '#lib/banto/groupPublication.js';
import {
	HubRegistry,
	DemoConflictError,
	DemoValidationError,
	DemoRevisionConflictError
} from './hubState';
import { createHubSocketRoute } from './hubStream';
import { createHubRoutes } from './hubRoutes';
import { classifyLogFeedResponse } from '#lib/banto/logFeed.js';
import type { TagInput } from '#lib/banto/tagRegistryAdmin.js';

const NEW_TAG: TagInput = {
	name: 'added',
	collectionGroupId: 2,
	address: '40100',
	dataType: 'u16',
	decimals: 0,
	enabled: true
};

describe('HubRegistry（模擬の登録）', () => {
	it('初期のデータ: 接続 2 本・グループ 2 つ・タグ 20 本（数値・bit・文字列）', () => {
		const r = new HubRegistry();
		expect(r.connections).toHaveLength(2);
		expect(r.groups).toHaveLength(2);
		expect(r.tags).toHaveLength(20);
		const types = new Set(r.tags.map((t) => t.dataType));
		expect(types.has('bit') && types.has('f32') && types.has('string')).toBe(true);
	});

	it('公開停止の確認で購読数と直近のキー件数を区別し、取得できない件数をゼロと表示しない', () => {
		const info = new HubRegistry().publication(2);
		Object.assign(info.activity, {
			websocketSubscriptions: 3,
			grpcSubscriptions: 2,
			restRecentKeys: { count: 4, lowerBound: true },
			mcpRecentKeys: { count: 1, lowerBound: false }
		});
		const rest = stopMessage('rest', '試験', info);
		expect(rest).toContain('WebSocket の購読数は 3 件');
		expect(rest).toContain('直近 5 分間に利用した API キーは 4 件以上');
		expect(stopMessage('mcp', '試験', info)).toContain('キーは 1 件です');
		expect(stopMessage('grpc', '試験', info)).toContain('値の購読数は 2 件');
		expect(stopMessage('opcua', '試験', info)).toContain('セッション数は取得できません');
		expect(routeState('mqtt', info)).toBe('停止中');
		info.activity.mqttRunning = true;
		expect(routeState('mqtt', info)).toBe('ブローカーに未接続');
		info.activity.mqttConnected = true;
		expect(routeState('mqtt', info)).toBe('ブローカーに接続済み');
	});

	it('登録・編集・削除が revision を進め、catalog に出る', () => {
		const r = new HubRegistry();
		const rev0 = r.revision;
		const created = r.createTag(NEW_TAG);
		expect(r.revision).toBe(rev0 + 1);
		expect(r.catalog().tags).toHaveLength(21);
		const updated = r.updateTag(created.id, { ...NEW_TAG, unit: 'rpm', expectedRevision: 1 });
		expect(updated.revision).toBe(2);
		expect(() => r.updateTag(created.id, { ...NEW_TAG, expectedRevision: 1 })).toThrow(
			DemoRevisionConflictError
		);
		r.deleteTag(created.id);
		expect(r.catalog().tags).toHaveLength(20);
	});

	it('更新で writeKind を省いても生存信号は残り、書き込み不可にする更新は断る', () => {
		const r = new HubRegistry();
		const hb = r.createTag({ ...NEW_TAG, writeKind: 'heartbeat' });
		const { writeKind: _omit, ...rest } = { ...NEW_TAG, writeKind: undefined };
		void _omit;
		expect(r.updateTag(hb.id, rest).writeKind).toBe('heartbeat');
		expect(r.updateTagsBatch([{ ...rest, id: hb.id, unit: 'x' }], false).ok).toBe(true);
		expect(r.tag(hb.id)?.writeKind).toBe('heartbeat');
		expect(() => r.updateTag(hb.id, { ...rest, address: '30100' })).toThrow(DemoValidationError);
		expect(() => r.updateTagsBatch([{ ...rest, id: hb.id, address: '30100' }], false)).toThrow(
			'生存信号'
		);
	});

	it('入力の writable は null でも断り、何も変えない', () => {
		const r = new HubRegistry();
		const current = r.tags[0];
		const before = { tags: r.tags, revision: r.revision };
		for (const writable of [true, false, null]) {
			const input = { ...NEW_TAG, writable } as TagInput;
			expect(() => r.createTag(input)).toThrow(DemoValidationError);
			expect(() => r.updateTag(current.id, input)).toThrow(DemoValidationError);
			for (const result of [
				r.createTagsBatch([NEW_TAG, input], false),
				r.updateTagsBatch([{ ...input, id: current.id }], true)
			]) {
				expect(result).toMatchObject({ ok: false, count: 0 });
				expect(result.errors.map((e) => e.fieldErrors[0].field)).toEqual(['writable']);
			}
		}
		expect(r).toMatchObject(before);
	});

	it('返すタグの writable は実効の値で、印は更新で保つ', () => {
		const r = new HubRegistry();
		const created = r.createTag(NEW_TAG);
		expect(created).toMatchObject({ writable: true, readOnlyMark: false });
		r.tag(created.id)!.readOnlyMark = true;
		expect(r.updateTag(created.id, NEW_TAG)).toMatchObject({
			writable: false,
			readOnlyMark: true
		});
		expect(r.updateTagsBatch([{ ...NEW_TAG, id: created.id }], false).tags?.[0]).toMatchObject({
			writable: false,
			readOnlyMark: true
		});
		// 印のあるタグを生存信号にする変更は断る。
		expect(() => r.updateTag(created.id, { ...NEW_TAG, writeKind: 'heartbeat' })).toThrow(
			'生存信号'
		);
		// グループの許可を変えた後は、古い値を返さない。
		r.tag(created.id)!.readOnlyMark = false;
		r.group(NEW_TAG.collectionGroupId)!.writable = false;
		expect(r.tagViews().find((t) => t.id === created.id)?.writable).toBe(false);
	});

	it('書けない生存信号が新しく生まれる変更だけを断り、何も変えない', () => {
		const r = new HubRegistry();
		const input: TagInput = { ...NEW_TAG, writeKind: 'heartbeat' };
		const group = r.group(NEW_TAG.collectionGroupId)!;
		expect(() => r.createTag({ ...input, address: '30100' })).toThrow('生存信号');
		expect(() => r.createTag({ ...input, tagKind: 'computed' })).toThrow('書き込み可のタグ');
		group.writable = false;
		const before = { tags: r.tags, revision: r.revision };
		expect(() => r.createTag(input)).toThrow('生存信号');
		expect(() => r.createTagsBatch([input], true)).toThrow('生存信号');
		expect(r).toMatchObject(before);

		group.writable = true;
		const hb = r.createTag(input);
		const other = r.createGroup({
			name: 'closed',
			plcConnectionId: group.plcConnectionId,
			periodMs: 1000,
			enabled: true,
			writable: false
		});
		expect(() => r.updateTag(hb.id, { ...NEW_TAG, collectionGroupId: other.id })).toThrow(
			'生存信号'
		);
		expect(r.tag(hb.id)?.collectionGroupId).toBe(group.id);
		// 前から書けない生存信号は、無関係な編集を止めない。
		group.writable = false;
		expect(r.updateTag(hb.id, { ...NEW_TAG, unit: 'x' })).toMatchObject({
			unit: 'x',
			writeKind: 'heartbeat'
		});
	});

	it('読み取り専用の番地・計算のタグは、印が無くても書けない', () => {
		const r = new HubRegistry();
		expect(r.tagWritable(r.createTag(NEW_TAG))).toBe(true);
		expect(r.tagWritable(r.createTag({ ...NEW_TAG, name: 'ro', address: '30100' }))).toBe(false);
		expect(r.tagWritable(r.createTag({ ...NEW_TAG, name: 'c', tagKind: 'computed' }))).toBe(false);
	});

	it('同じグループの名前の重複・存在しないグループは検証で断る', () => {
		const r = new HubRegistry();
		expect(() => r.createTag({ ...NEW_TAG, name: 'pump_flow' })).toThrow(DemoValidationError);
		expect(() => r.createTag({ ...NEW_TAG, collectionGroupId: 99 })).toThrow(DemoValidationError);
	});

	it('一括の作成は 1 本でもエラーなら 1 本も作らない', () => {
		const r = new HubRegistry();
		const result = r.createTagsBatch([NEW_TAG, { ...NEW_TAG, name: '' }], false);
		expect(result.ok).toBe(false);
		expect(r.tags).toHaveLength(20);
		expect(r.createTagsBatch([NEW_TAG], true).ok).toBe(true);
		expect(r.tags).toHaveLength(20);
		expect(r.createTagsBatch([NEW_TAG], false).ok).toBe(true);
		expect(r.tags).toHaveLength(21);
	});

	it('更新で comment を省くと保存済みが残り、空文字なら消える', () => {
		const r = new HubRegistry();
		const before = r.tags.find((t) => t.comment !== '')!;
		expect(before).toBeDefined();
		const { id, revision: _revision, ...rest } = before;
		const { comment, ...withoutComment } = rest;
		expect(comment).not.toBe('');
		r.updateTagsBatch([{ ...withoutComment, id, enabled: false }], false);
		const kept = r.tag(id)!;
		expect(kept.enabled).toBe(false);
		expect(kept.comment).toBe(comment);
		r.updateTag(id, { ...withoutComment, enabled: true });
		expect(r.tag(id)!.comment).toBe(comment);
		r.updateTagsBatch([{ ...withoutComment, id, comment: '' }], false);
		expect(r.tag(id)!.comment).toBe('');
	});

	it('接続・グループの削除は配下ごと消し、通知する', () => {
		const r = new HubRegistry();
		const rev0 = r.revision;
		const g1 = r.groups[0];
		const inGroup = r.tags.filter((t) => t.collectionGroupId === g1.id).length;
		expect(inGroup).toBeGreaterThan(0);
		expect(r.deleteGroup(g1.id)).toEqual({ deletedTags: inGroup });
		expect(r.groups.some((g) => g.id === g1.id)).toBe(false);
		expect(r.tags.some((t) => t.collectionGroupId === g1.id)).toBe(false);
		expect(r.revision).toBe(rev0 + 1);
		// 配下にグループとタグが残っているもう一方の接続を消す（連鎖）。
		const conn = r.connections.find((c) => r.groups.some((g) => g.plcConnectionId === c.id))!;
		const groupIds = r.groups.filter((g) => g.plcConnectionId === conn.id).map((g) => g.id);
		const tagCount = r.tags.filter((t) => groupIds.includes(t.collectionGroupId)).length;
		expect(groupIds.length).toBeGreaterThan(0);
		expect(tagCount).toBeGreaterThan(0);
		const tagsBefore = r.tags.length;
		const result = r.deleteConnection(conn.id);
		expect(result).toEqual({ deletedGroups: groupIds.length, deletedTags: tagCount });
		expect(r.connections.some((c) => c.id === conn.id)).toBe(false);
		expect(r.groups.some((g) => g.plcConnectionId === conn.id)).toBe(false);
		expect(r.tags.some((t) => groupIds.includes(t.collectionGroupId))).toBe(false);
		expect(r.tags).toHaveLength(tagsBefore - tagCount);
		expect(r.revision).toBe(rev0 + 2);
	});

	it('一括更新の名前の一意は、更新後の状態（同じバッチの他の行を含む）で見る', () => {
		const r = new HubRegistry();
		const empty = r.createGroup({
			name: 'empty',
			plcConnectionId: r.connections[0].id,
			periodMs: 1000,
			enabled: true,
			writable: false
		});
		const a = r.tags.find((t) => t.collectionGroupId === r.groups[0].id)!;
		const second = r.createTag({ ...NEW_TAG, name: a.name, collectionGroupId: r.groups[1].id });
		const b = r.tag(second.id)!;
		const toInput = (t: typeof a, groupId: number) =>
			({ ...t, collectionGroupId: groupId }) as unknown as TagInput & { id: number };
		const rows = [toInput(a, empty.id), toInput(b, empty.id)];
		const before = r.tags.map((t) => t.collectionGroupId);
		for (const dryRun of [true, false]) {
			const res = r.updateTagsBatch(rows, dryRun);
			expect(res.ok).toBe(false);
			expect(res.errors.map((e) => e.index)).toEqual([0, 1]);
		}
		expect(r.tags.map((t) => t.collectionGroupId)).toEqual(before);
		// 片方だけ移すのは通る。
		expect(r.updateTagsBatch([rows[0]], false).ok).toBe(true);
		// 名前を入れ替える一括は、元の状態では重複でも結果は一意なので通る。
		const x = r.tags.find((t) => t.collectionGroupId === r.groups[1].id && t.id !== b.id)!;
		const swap = [
			{ ...toInput(b, b.collectionGroupId), name: x.name },
			{ ...toInput(x, x.collectionGroupId), name: b.name }
		];
		expect(r.updateTagsBatch(swap, false).ok).toBe(true);
	});

	it('一括更新の expectedRevision が合わない行は行エラーで、全件を反映しない（dry run も）', () => {
		const r = new HubRegistry();
		const [a, b] = r.tags;
		const row = (t: typeof a, extra: object) =>
			({ ...t, unit: 'zz', ...extra }) as unknown as TagInput & { id: number };
		const rev0 = r.revision;
		const rows = [
			row(a, { expectedRevision: a.revision }),
			row(b, { expectedRevision: b.revision + 5 })
		];
		for (const dryRun of [true, false]) {
			const res = r.updateTagsBatch(rows, dryRun);
			expect(res.ok).toBe(false);
			expect(res.errors).toHaveLength(1);
			expect(res.errors[0].index).toBe(1);
			expect(res.errors[0].id).toBe(b.id);
			expect(res.errors[0].fieldErrors.map((e) => e.field)).toEqual(['expectedRevision']);
		}
		expect(r.tag(a.id)!.unit).toBe(a.unit);
		expect(r.revision).toBe(rev0);
		// 合えば通る（省略も通る）。
		const ok = r.updateTagsBatch([row(a, { expectedRevision: a.revision }), row(b, {})], false);
		expect(ok.ok).toBe(true);
		expect(r.tag(a.id)!.unit).toBe('zz');
	});
});

/** 模擬の WebSocket の相手（画面）の代わり。 */
function fakeConnection() {
	const sent: Record<string, unknown>[] = [];
	let onMessage: (data: string) => void = () => {};
	let onClose: () => void = () => {};
	const connection: DemoSocketConnection = {
		url: new URL('http://localhost/api/v1/stream'),
		params: {},
		protocols: [],
		send: (data) => sent.push(JSON.parse(data) as Record<string, unknown>),
		close: () => onClose(),
		onMessage: (l) => (onMessage = l),
		onClose: (l) => (onClose = l as () => void)
	};
	return {
		connection,
		sent,
		say: (m: unknown) => onMessage(JSON.stringify(m)),
		hangUp: () => onClose()
	};
}

describe('/api/v1/stream の模擬', () => {
	beforeEach(() => vi.useFakeTimers());
	afterEach(() => vi.useRealTimers());

	it('購読の直後に 1 回のスナップショット、以後は周期で変わった値だけ', () => {
		let now = 1_700_000_000_000;
		const registry = new HubRegistry();
		const peer = fakeConnection();
		createHubSocketRoute(registry, () => now).connect(peer.connection);
		peer.say({ op: 'subscribe', id: 1, tags: ['line1.press.*'], mode: 'on_change' });
		const snapshot = peer.sent[0] as { op: string; id: number; values: { tag: string }[] };
		expect(snapshot.op).toBe('data');
		expect(snapshot.id).toBe(1);
		expect(snapshot.values).toHaveLength(10);
		expect(snapshot.values.every((v) => v.tag.startsWith('line1.press.'))).toBe(true);

		// 数十秒進めると、変わった値（bit の切り替えなど）だけの差分が届く。
		const before = peer.sent.length;
		for (let i = 0; i < 120; i++) {
			now += 250;
			vi.advanceTimersByTime(250);
		}
		const deltas = peer.sent.slice(before) as { values: { id: number }[] }[];
		expect(deltas.length).toBeGreaterThan(0);
		for (const d of deltas) expect(d.values.length).toBeLessThanOrEqual(10);
	});

	it('ids の購読・登録の変更で config_changed・解除でタイマーが止まる', () => {
		const registry = new HubRegistry();
		const peer = fakeConnection();
		createHubSocketRoute(registry).connect(peer.connection);
		peer.say({ op: 'subscribe', id: 7, ids: [1, 2] });
		expect((peer.sent[0] as { values: unknown[] }).values).toHaveLength(2);
		registry.createTag(NEW_TAG);
		expect(peer.sent.some((m) => m.op === 'config_changed')).toBe(true);

		peer.hangUp();
		const count = peer.sent.length;
		vi.advanceTimersByTime(5000);
		registry.createTag({ ...NEW_TAG, name: 'again' });
		expect(peer.sent).toHaveLength(count);
		expect(vi.getTimerCount()).toBe(0);
	});

	it('無効にしたタグは v: null・q: bad を 1 回送り、有効に戻すと値が戻る（タグ単体・グループ）', () => {
		let now = 1_700_000_000_000;
		const registry = new HubRegistry();
		const peer = fakeConnection();
		createHubSocketRoute(registry, () => now).connect(peer.connection);
		peer.say({ op: 'subscribe', id: 1, tags: ['line1.press.*'], mode: 'on_change' });
		type Row = { id: number; v: number | null; q: string; t: number };
		const rowsOf = (from: number) =>
			peer.sent.slice(from).flatMap((m) => (m.values as Row[] | undefined) ?? []);
		const tag = registry.tags.find((t) => t.collectionGroupId === registry.groups[0].id)!;
		const step = () => {
			now += 250;
			vi.advanceTimersByTime(250);
		};

		// タグ単体。
		let from = peer.sent.length;
		registry.updateTag(tag.id, { ...tag, enabled: false } as unknown as TagInput);
		step();
		let rows = rowsOf(from).filter((r) => r.id === tag.id);
		expect(rows).toHaveLength(1);
		expect(rows[0]).toMatchObject({ v: null, q: 'bad' });
		// 無効のままなら再送しない。
		from = peer.sent.length;
		for (let i = 0; i < 8; i++) step();
		expect(rowsOf(from).filter((r) => r.id === tag.id)).toHaveLength(0);
		// 有効に戻すと、値が good で戻る。
		from = peer.sent.length;
		registry.updateTag(tag.id, { ...registry.tag(tag.id)!, enabled: true } as unknown as TagInput);
		step();
		rows = rowsOf(from).filter((r) => r.id === tag.id);
		expect(rows).toHaveLength(1);
		expect(rows[0].q).toBe('good');

		// グループ。
		const { writable: _writable, ...group } = registry.groups[0];
		const inGroup = registry.tags.filter((t) => t.collectionGroupId === group.id).length;
		from = peer.sent.length;
		registry.updateGroup(group.id, { ...group, querySql: undefined, enabled: false });
		step();
		rows = rowsOf(from);
		expect(rows).toHaveLength(inGroup);
		expect(rows.every((r) => r.v === null && r.q === 'bad')).toBe(true);
		from = peer.sent.length;
		registry.updateGroup(group.id, { ...group, querySql: undefined, enabled: true });
		step();
		rows = rowsOf(from);
		expect(rows).toHaveLength(inGroup);
		expect(rows.every((r) => r.q === 'good')).toBe(true);

		// 削除は「消えた」通知を送らない。
		from = peer.sent.length;
		registry.deleteTag(tag.id);
		step();
		expect(rowsOf(from).filter((r) => r.id === tag.id)).toHaveLength(0);
		peer.hangUp();
	});

	it('購読直後のスナップショットは無効のタグも v: null・q: bad で載せる', () => {
		const registry = new HubRegistry();
		const tag = registry.tags[0];
		registry.updateTag(tag.id, { ...tag, enabled: false } as unknown as TagInput);
		const now = 1_700_000_000_000;
		const peer = fakeConnection();
		createHubSocketRoute(registry, () => now).connect(peer.connection);
		peer.say({ op: 'subscribe', id: 1, ids: [tag.id], mode: 'on_change' });
		const first = peer.sent[0] as { values: { id: number; v: unknown; q: string; t: number }[] };
		expect(first.values).toEqual([
			expect.objectContaining({ id: tag.id, v: null, q: 'bad', t: now })
		]);
		peer.hangUp();
	});

	it('形の悪い購読は error、ping は pong', () => {
		const peer = fakeConnection();
		createHubSocketRoute(new HubRegistry()).connect(peer.connection);
		peer.say({ op: 'subscribe', id: 1, tags: [] });
		peer.say({ op: 'subscribe', id: 2, tags: ['a.*'] });
		peer.say({ op: 'ping' });
		expect(peer.sent.map((m) => m.op)).toEqual(['error', 'error', 'pong']);
		peer.hangUp();
	});
});

describe('/api/log-feed の模擬', () => {
	it('空のログを返し、画面の分類で ok になる（クエリは受け流す）', async () => {
		const route = createHubRoutes().find((r) => r.method === 'GET' && r.path === '/api/log-feed')!;
		expect(route).toBeDefined();
		const response = await route.handle({
			method: 'GET',
			url: new URL('http://demo.test/api/log-feed?cursor=x&limit=50'),
			params: {},
			headers: new Headers(),
			signal: new AbortController().signal,
			text: async () => '',
			json: async () => ({}) as never
		});
		expect(response.status).toBe(200);
		const outcome = classifyLogFeedResponse(response.status, await response.json());
		expect(outcome).toMatchObject({ kind: 'ok', response: { entries: [], more: false } });
	});
});

describe('/api/opcua-settings の模擬', () => {
	it('Hub の既定を返す', async () => {
		const route = createHubRoutes().find(
			(r) => r.method === 'GET' && r.path === '/api/opcua-settings'
		)!;
		expect(route).toBeDefined();
		const response = await route.handle({
			method: 'GET',
			url: new URL('http://demo.test/api/opcua-settings'),
			params: {},
			headers: new Headers(),
			signal: new AbortController().signal,
			text: async () => '',
			json: async () => ({}) as never
		});
		expect(response.status).toBe(200);
		expect(await response.json()).toEqual({
			enabled: false,
			bind: '127.0.0.1',
			port: 4840,
			endpointPath: '/',
			namespaceUri: 'urn:banto:opcua:tags',
			advertisedHost: null,
			secureEndpoint: true,
			signOnlyEndpoint: false,
			plainEndpoint: false,
			requireApiKey: false,
			revision: 'd'.repeat(64)
		});
	});
});

describe('HubRegistry.offsetAddress（模擬のアドレス移動）', () => {
	const item = (o: Record<string, unknown>) =>
		({
			connectionId: 1,
			address: 'D100',
			dataType: 'u16',
			n: 1,
			unit: 'points',
			...o
		}) as Parameters<HubRegistry['offsetAddress']>[0];
	const slmp = () => new HubRegistry().connections.find((c) => c.protocol !== 'modbus-tcp')!;
	const modbus = () => new HubRegistry().connections.find((c) => c.protocol === 'modbus-tcp')!;

	it('points は型のワード数ぶん・words は n ワード動かす', () => {
		const r = new HubRegistry();
		const id = slmp().id;
		expect(r.offsetAddress(item({ connectionId: id, n: 3 }))).toMatchObject({
			ok: true,
			canonical: 'D103'
		});
		expect(r.offsetAddress(item({ connectionId: id, dataType: 'f32', n: 3 }))).toMatchObject({
			ok: true,
			canonical: 'D106'
		});
		expect(
			r.offsetAddress(item({ connectionId: id, dataType: 'f32', n: 3, unit: 'words' }))
		).toMatchObject({
			canonical: 'D103'
		});
	});

	it('文字列は stringLength（ワード数）そのままの幅で動かし、parseAddress は wordCount を返す', () => {
		const r = new HubRegistry();
		const id = slmp().id;
		expect(
			r.offsetAddress(
				item({ connectionId: id, address: 'D200', dataType: 'string', stringLength: 8, n: 1 })
			)
		).toMatchObject({ ok: true, canonical: 'D208', wordCount: 8 });
		expect(
			r.parseAddress(id, { tagKind: 'plc', address: 'D200', dataType: 'string', stringLength: 8 })
		).toMatchObject({ ok: true, wordCount: 8 });
		expect(
			r.parseAddress(id, { tagKind: 'plc', address: 'D200', dataType: 'string', stringLength: 0 })
		).toMatchObject({ ok: true, wordCount: null });
	});

	it('Modbus の桁を保つ・範囲外・解析できない・接続なしは行ごとの誤り', () => {
		const r = new HubRegistry();
		expect(
			r.offsetAddress(item({ connectionId: modbus().id, address: '40001', n: 10 }))
		).toMatchObject({ ok: true, canonical: '40011' });
		expect(r.offsetAddress(item({ connectionId: slmp().id, n: -500 }))).toMatchObject({
			ok: false
		});
		expect(r.offsetAddress(item({ connectionId: slmp().id, address: 'zzz' }))).toMatchObject({
			ok: false
		});
		expect(r.offsetAddress(item({ connectionId: 9999 }))).toEqual({
			ok: false,
			message: '接続 9999 が見つかりません'
		});
	});
});

describe('/api/tags/:id/write の模擬（#1280 PR2）', () => {
	const call = async (
		routes: ReturnType<typeof createHubRoutes>,
		method: 'GET' | 'POST' | 'PUT',
		path: string,
		body?: unknown
	) => {
		const pattern = path.replace(/\/\d+(?=\/|$)/, '/:id');
		const route = routes.find((r) => r.method === method && r.path === pattern)!;
		expect(route).toBeDefined();
		return route.handle({
			method,
			url: new URL(`http://demo.test${path}`),
			params: { id: path.split('/')[3] },
			headers: new Headers(),
			signal: new AbortController().signal,
			text: async () => '',
			json: async () => body as never
		});
	};

	it('公開設定はグループ単位で保存し、確認後の更新と不完全な設定を拒否する', async () => {
		const registry = new HubRegistry();
		const routes = createHubRoutes(registry);
		const path = '/api/collection-groups/2/publication';
		const initial = registry.publication(2);
		expect(await (await call(routes, 'GET', path)).json()).toEqual(initial);
		const next = { ...initial.configured, mqtt: false };
		const changed = await call(routes, 'PUT', path, next);
		expect(await changed.json()).toMatchObject({ configured: next });
		const revision = registry.revision;
		await call(routes, 'PUT', path, next);
		expect(registry.revision).toBe(revision);
		expect(registry.publication(1).configured.mqtt).toBe(true);
		expect(() =>
			registry.setPublication(2, initial.configured, publicationExpectation(initial))
		).toThrow(DemoConflictError);
		expect((await call(routes, 'PUT', path, { rest: false })).ok).toBe(false);
		expect(await (await call(routes, 'GET', path)).json()).toMatchObject({ configured: next });
	});

	it('書き込みを許可しないグループのタグは書けず、グループの更新では許可を変えられない', async () => {
		const registry = new HubRegistry();
		const routes = createHubRoutes(registry);
		const tag = registry.tags.find((t) => t.dataType === 'u16')!;
		const group = registry.group(tag.collectionGroupId)!;
		group.writable = false;
		const view = await (await call(routes, 'GET', `/api/tags/${tag.id}/write-target`)).json();
		expect(view).toMatchObject({ writable: false, reason: 'not_writable' });
		const { id, writable: _writable, querySql: _querySql, ...input } = group;
		expect(registry.updateGroup(id, input).writable).toBe(false);
		const res = await call(routes, 'PUT', `/api/collection-groups/${id}`, {
			...input,
			writable: true
		});
		expect(res.status).toBe(422);
	});

	it('書込みの許可の口: 確認の値で照合し、ヘッダ無しは 428、生存信号があると外せない', async () => {
		const registry = new HubRegistry();
		const routes = createHubRoutes(registry);
		const tag = registry.tags.find((t) => t.dataType === 'u16')!;
		const id = tag.collectionGroupId;
		const path = `/api/collection-groups/${id}/write-permission`;
		const put = (expected: string | null, body: unknown) =>
			routes
				.find(
					(r) => r.method === 'PUT' && r.path === '/api/collection-groups/:id/write-permission'
				)!
				.handle({
					method: 'PUT',
					url: new URL(`http://demo.test${path}`),
					params: { id: String(id) },
					headers: new Headers(
						expected === null ? {} : { 'X-Banto-Expected-Write-Permission': expected }
					),
					signal: new AbortController().signal,
					text: async () => '',
					json: async () => body as never
				});
		const show = async () => (await call(routes, 'GET', path)).json();
		const shown = await show();
		expect(shown).toMatchObject({ writable: true, applied: true, held: false, heartbeatTags: [] });
		expect(shown.switchedTags).toContainEqual({ id: tag.id, name: tag.name });
		const off = { writable: false };
		expect((await put(null, off)).status).toBe(428);
		expect((await put(shown.confirmation, { writable: false, rest: true })).status).toBe(422);
		registry.createTag({ ...NEW_TAG, collectionGroupId: id });
		expect((await put(shown.confirmation, off)).status).toBe(409);
		expect(registry.group(id)!.writable).toBe(true);

		const saved = await (await put((await show()).confirmation, off)).json();
		expect(saved).toMatchObject({ writable: false });
		expect(registry.tagViews().find((t) => t.id === tag.id)!.writable).toBe(false);
		await put(saved.confirmation, { writable: true });
		expect(registry.tagViews().find((t) => t.id === tag.id)!.writable).toBe(true);

		tag.readOnlyMark = true;
		expect((await show()).readOnlyTags).toEqual([{ id: tag.id, name: tag.name }]);
		tag.readOnlyMark = false;
		tag.writeKind = 'heartbeat';
		const blocked = await show();
		expect(blocked.heartbeatTags).toEqual([tag.name]);
		expect((await put(blocked.confirmation, off)).status).toBe(422);
		expect(registry.group(id)!.writable).toBe(true);
	});

	it('「以前の設定で読み取り専用」の印は、確認の値を付けて、一覧に出たタグだけ外せる', async () => {
		const registry = new HubRegistry();
		const tag = registry.tags.find((t) => t.dataType === 'u16')!;
		tag.readOnlyMark = true;
		const id = tag.collectionGroupId;
		const view = () => registry.tagViews().find((t) => t.id === tag.id)!;
		const path = '/api/collection-groups/:id/write-permission/clear-read-only';
		const route = createHubRoutes(registry).find((r) => r.method === 'POST' && r.path === path)!;
		const clear = (expected: string | null, tagIds: number[]) =>
			route.handle({
				method: 'POST',
				url: new URL(`http://demo.test${path.replace(':id', String(id))}`),
				params: { id: String(id) },
				headers: new Headers(
					expected === null ? {} : { 'X-Banto-Expected-Write-Permission': expected }
				),
				signal: new AbortController().signal,
				text: async () => '',
				json: async () => ({ tagIds }) as never
			});
		const { confirmation, readOnlyTags } = registry.writePermission(id);
		expect(readOnlyTags).toEqual([{ id: tag.id, name: tag.name }]);
		expect(view()).toMatchObject({ writable: false, notWritableReason: 'readOnlyMark' });
		expect((await clear(null, [tag.id])).status).toBe(428);
		expect((await clear('old', [tag.id])).status).toBe(409);
		expect((await clear(confirmation, [])).status).toBe(422);
		expect((await clear(confirmation, [tag.id, 9999])).status).toBe(422);
		expect(view().readOnlyMark).toBe(true);
		const saved = await (await clear(confirmation, [tag.id])).json();
		expect(saved).toMatchObject({ writable: true, readOnlyTags: [] });
		expect(view()).toMatchObject({ writable: true, notWritableReason: null });
		expect(view().revision).toBe(tag.revision + 1);
	});

	it('一括の dry run は新しく書けるようになるタグを返し、保存でヘッダの値を照合する', async () => {
		const registry = new HubRegistry();
		const post = async (path: string, body: unknown, expected?: string) =>
			createHubRoutes(registry)
				.find((r) => r.method === 'POST' && r.path === path)!
				.handle({
					method: 'POST',
					url: new URL(`http://demo.test${path}`),
					params: {},
					headers: new Headers(expected ? { 'X-Banto-Expected-Write-Permission': expected } : {}),
					signal: new AbortController().signal,
					text: async () => '',
					json: async () => body as never
				});
		const dry = async (path: string, tags: unknown[]) =>
			(await (await post(path, { tags, dryRun: true })).json()).newlyWritable;
		const publish = (rest: boolean, others: boolean) =>
			registry.setPublication(
				2,
				{ rest, grpc: others, mcp: others, mqtt: false, opcua: false },
				null
			);

		// 新しいタグ。確認の後に公開が変われば断り、何も作らない。
		const create = '/api/tags/batch';
		const count = registry.tags.length;
		const shown = await dry(create, [NEW_TAG]);
		expect(shown.groups).toEqual([
			{
				groupId: 2,
				connectionName: registry.connection(2)!.name,
				groupName: 'pump',
				tags: ['added'],
				writeRoutes: ['rest', 'grpc', 'mcp']
			}
		]);
		publish(true, false);
		const body = { tags: [NEW_TAG], dryRun: false };
		const refused = await post(create, body, shown.confirmation);
		expect(refused.status).toBe(409);
		expect(await refused.json()).toMatchObject({ kind: 'conflict' });
		expect(registry.tags).toHaveLength(count);
		const again = await dry(create, [NEW_TAG]);
		expect(again.groups[0].writeRoutes).toEqual(['rest']);
		const saved = await (await post(create, body, again.confirmation)).json();
		expect(saved).toMatchObject({ ok: true, count: 1 });
		expect(saved.newlyWritable).toBeUndefined();

		// 更新: 同じグループの中の変更は数えず、経路が増えるグループへの移動は数える。
		const update = '/api/tags/batch-update';
		const {
			revision: _revision,
			readOnlyMark: _mark,
			...tag
		} = registry.tags.find((t) => t.name === 'added')!;
		expect((await dry(update, [{ ...tag, address: '40101' }])).groups).toEqual([]);
		const toPress = [{ ...tag, collectionGroupId: 1, address: 'D900' }];
		expect((await dry(update, toPress)).groups[0]).toMatchObject({ groupId: 1, tags: ['added'] });
		publish(true, true);
		expect((await dry(update, toPress)).groups).toEqual([]);

		// 書けない番地から書ける番地へ。
		const stored = registry.tag(tag.id)!;
		stored.address = '30100';
		expect((await dry(update, [{ ...tag, address: '40101' }])).groups[0].tags).toEqual(['added']);
		// 書けないグループへの登録は数えない。
		registry.group(2)!.writable = false;
		expect((await dry(create, [{ ...NEW_TAG, name: 'closed' }])).groups).toEqual([]);
	});

	it('1 件の追加・編集もヘッダの値を照合し、違えば何も変えない', async () => {
		const registry = new HubRegistry();
		const send = async (method: string, path: string, body: unknown, expected?: string) => {
			const id = path.match(/\/(\d+)$/)?.[1];
			const pattern = id ? '/api/tags/:id' : path;
			return createHubRoutes(registry)
				.find((r) => r.method === method && r.path === pattern)!
				.handle({
					method,
					url: new URL(`http://demo.test${path}`),
					params: id ? { id } : {},
					headers: new Headers(expected ? { 'X-Banto-Expected-Write-Permission': expected } : {}),
					signal: new AbortController().signal,
					text: async () => '',
					json: async () => body as never
				});
		};
		const dry = async (path: string, tag: unknown) =>
			(await (await send('POST', path, { tags: [tag], dryRun: true })).json()).newlyWritable
				.confirmation as string;

		// 追加: 確認の後にグループの許可が変わったら断る。
		const count = registry.tags.length;
		const shown = await dry('/api/tags/batch', NEW_TAG);
		registry.group(2)!.writable = false;
		const refused = await send('POST', '/api/tags', NEW_TAG, shown);
		expect(refused.status).toBe(409);
		expect(await refused.json()).toMatchObject({ kind: 'conflict' });
		expect(registry.tags).toHaveLength(count);
		const again = await dry('/api/tags/batch', NEW_TAG);
		const created = await send('POST', '/api/tags', NEW_TAG, again);
		expect(created.status).toBe(201);

		// 編集: 書けないグループから書けるグループへ。
		const { id } = (await created.json()) as { id: number };
		const path = `/api/tags/${id}`;
		const moved = { ...NEW_TAG, collectionGroupId: 1, address: 'D900', expectedRevision: 1 };
		expect((await send('PUT', path, moved, again)).status).toBe(409);
		expect(registry.tag(id)).toMatchObject({ collectionGroupId: 2, revision: 1 });
		const seen = await dry('/api/tags/batch-update', { id, ...moved });
		expect((await send('PUT', path, moved, seen)).ok).toBe(true);
		expect(registry.tag(id)).toMatchObject({ collectionGroupId: 1, revision: 2 });
	});

	it('書き込み不可のタグは理由を返し、書き込めるタグは ok で現在値に反映する', async () => {
		const registry = new HubRegistry();
		const routes = createHubRoutes(registry);
		const tag = registry.tags.find((t) => t.dataType === 'u16')!;
		tag.readOnlyMark = true;
		const closed = await (await call(routes, 'GET', `/api/tags/${tag.id}/write-target`)).json();
		expect(closed).toMatchObject({ writable: false, reason: 'not_writable', target: '' });

		tag.readOnlyMark = false;
		const view = await (await call(routes, 'GET', `/api/tags/${tag.id}/write-target`)).json();
		expect(view).toMatchObject({ writable: true, destination: 'simulator' });
		const stale = await call(routes, 'POST', `/api/tags/${tag.id}/write`, {
			v: 42,
			expectedTarget: 'old'
		});
		expect(stale.status).toBe(409);
		const ok = await call(routes, 'POST', `/api/tags/${tag.id}/write`, {
			v: 42,
			expectedTarget: view.target
		});
		expect(ok.status).toBe(200);
		expect(await ok.json()).toMatchObject({ result: 'ok', tagId: tag.id });
		expect(registry.writtenValues.get(tag.id)).toBe(42);
	});

	it('文字列の書き込みは保存し、未対応の型は 422 で断る', async () => {
		const registry = new HubRegistry();
		const routes = createHubRoutes(registry);
		const tag = registry.tags.find((t) => t.dataType === 'string')!;
		const view = await (await call(routes, 'GET', `/api/tags/${tag.id}/write-target`)).json();
		const ok = await call(routes, 'POST', `/api/tags/${tag.id}/write`, {
			v: 'ABC-01',
			expectedTarget: view.target
		});
		expect(ok.status).toBe(200);
		expect(registry.writtenValues.get(tag.id)).toBe('ABC-01');
		const bad = await call(routes, 'POST', `/api/tags/${tag.id}/write`, {
			v: { x: 1 },
			expectedTarget: view.target
		});
		expect(bad.status).toBe(422);
		expect(await bad.json()).toMatchObject({ error: 'unsupported_value_type', tagId: tag.id });
		expect(registry.writtenValues.get(tag.id)).toBe('ABC-01');
	});
});

describe('/api/heartbeats の模擬（#1502 段 2）', () => {
	it('生存信号のタグだけを 1 行ずつ返す（無ければ空）', async () => {
		const registry = new HubRegistry();
		const routes = createHubRoutes(registry);
		const route = routes.find((r) => r.method === 'GET' && r.path === '/api/heartbeats')!;
		expect(route).toBeDefined();
		const get = async () =>
			(
				await route.handle({
					method: 'GET',
					url: new URL('http://demo.test/api/heartbeats'),
					params: {},
					headers: new Headers(),
					signal: new AbortController().signal,
					text: async () => '',
					json: async () => undefined as never
				})
			).json();
		expect(await get()).toEqual([]);
		const tag = registry.tags.find((t) => t.dataType === 'u16')!;
		tag.writeKind = 'heartbeat';
		const rows = await get();
		expect(rows).toHaveLength(1);
		expect(rows[0]).toMatchObject({
			tagId: tag.id,
			target: 'simulator',
			writer: null,
			okCount: 0,
			consecutiveFailures: 0
		});
	});
});

describe('/api/collection/timing の模擬', () => {
	it('登録の収集グループを、接続の名前つきで返す', async () => {
		const registry = new HubRegistry();
		const route = createHubRoutes(registry).find((r) => r.path === '/api/collection/timing')!;
		const body = await (await route.handle({} as never)).json();
		expect(body.running).toBe(true);
		expect(body.groups.map((g: { groupId: number }) => g.groupId)).toEqual(
			registry.groups.map((g) => g.id)
		);
		expect(body.groups[0].connectionName).toBe(
			registry.connection(registry.groups[0].plcConnectionId)!.name
		);
	});
});
