import { describe, expect, it } from 'vitest';
import {
	createTagStopReasonResolver,
	liveConnectionIds,
	type TagStopReasonInput,
	type TagStopReasonTag
} from './tagStopReason';

const base: TagStopReasonInput = {
	connections: [
		{ id: 1, enabled: true },
		{ id: 2, enabled: false }
	],
	groups: [
		{ id: 10, plcConnectionId: 1, enabled: true },
		{ id: 11, plcConnectionId: 1, enabled: false },
		{ id: 20, plcConnectionId: 2, enabled: true }
	],
	collectionState: 'running',
	liveConnectionIds: [1]
};
const tag: TagStopReasonTag = { enabled: true, tagKind: 'plc', collectionGroupId: 10 };

function title(t: Partial<TagStopReasonTag>, input: Partial<TagStopReasonInput> = {}) {
	return createTagStopReasonResolver({ ...base, ...input })({ ...tag, ...t })?.title ?? null;
}

describe('createTagStopReasonResolver', () => {
	it('無効なもの（接続・グループ・タグ）を説明に出す', () => {
		expect(title({ collectionGroupId: 20 })).toBe('接続先が無効です');
		expect(title({ collectionGroupId: 11 })).toBe('収集グループが無効です');
		expect(title({ enabled: false })).toBe('タグが無効です');
	});

	it('無効は収集の停止より先', () => {
		expect(title({ enabled: false }, { collectionState: 'stopped' })).toBe('タグが無効です');
	});

	it('有効で収集が停止なら停止中', () => {
		expect(title({}, { collectionState: 'stopped' })).toBe('収集を停止しています');
		for (const tagKind of ['computed', 'db'] as const) {
			expect(title({ tagKind }, { collectionState: 'stopped' })).toBe('収集を停止しています');
		}
	});

	it('内部タグは収集の停止で停止中にしない（無効は出す）', () => {
		expect(title({ tagKind: 'internal' }, { collectionState: 'stopped' })).toBeNull();
		expect(title({ tagKind: 'internal', enabled: false })).toBe('タグが無効です');
	});

	it('停止以外の状態・状態が分からないときは理由なし', () => {
		for (const collectionState of ['running', 'starting', 'stopping', 'faulted', null]) {
			expect(title({}, { collectionState })).toBeNull();
		}
	});

	it('無効にした接続がまだ読んでいる間は、停止が出ていても理由なし', () => {
		expect(title({ collectionGroupId: 20 }, { liveConnectionIds: [2] })).toBeNull();
		expect(
			title({ collectionGroupId: 20 }, { liveConnectionIds: [2], collectionState: 'stopped' })
		).toBeNull();
		// タグ自身が無効なら、それは出す。
		expect(title({ collectionGroupId: 20, enabled: false }, { liveConnectionIds: [2] })).toBe(
			'タグが無効です'
		);
	});
});

describe('liveConnectionIds', () => {
	it('connected と reconnecting だけ', () => {
		const statuses = ['connected', 'reconnecting', 'stopped', 'unused'] as const;
		expect(
			liveConnectionIds(
				statuses.map((status, id) => ({ id, name: `c${id}`, status, attempt: null }))
			)
		).toEqual([0, 1]);
	});
});
