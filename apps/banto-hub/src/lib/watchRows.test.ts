import { describe, expect, it } from 'vitest';
import { buildWatchRowViews, externalNameResolver, type WatchRowTag } from './watchRows';
import { tagIdValueKey, type RowValue } from './banto/monitorValues';

const tag = (id: number, name = `t${id}`, groupId = 10): WatchRowTag => ({
	id,
	name,
	unit: null,
	collectionGroupId: groupId
});

describe('externalNameResolver', () => {
	const name = externalNameResolver(
		[{ id: 1, name: 'plc1' }],
		[{ id: 10, name: 'g1', plcConnectionId: 1 }]
	);
	it('接続.グループ.タグ を組む', () => {
		expect(name(tag(5, 'temp'))).toBe('plc1.g1.temp');
	});
	it('グループが無ければ ? とグループ id を出す', () => {
		expect(name(tag(5, 'temp', 99))).toBe('?.#99.temp');
	});
});

describe('buildWatchRowViews', () => {
	const base = {
		nameOf: (t: WatchRowTag) => `n.${t.name}`,
		values: new Map<string, RowValue>(),
		mode: 'live' as const,
		isFlashing: () => false
	};

	it('一覧を読む前は行を出さない', () => {
		expect(
			buildWatchRowViews({ ...base, ids: [1], loaded: false, tagById: new Map([[1, tag(1)]]) })
		).toEqual([]);
	});

	it('一覧に無い id は「確かめられない」行、あれば名前付きの行（保存の順）', () => {
		const rows = buildWatchRowViews({
			...base,
			ids: [2, 1],
			loaded: true,
			tagById: new Map([[1, tag(1)]]),
			isFlashing: (key) => key === tagIdValueKey(1)
		});
		expect(rows[0]).toEqual({ id: 2, unverified: true });
		expect(rows[1]).toMatchObject({ id: 1, name: 'n.t1', flashing: true });
	});
});
