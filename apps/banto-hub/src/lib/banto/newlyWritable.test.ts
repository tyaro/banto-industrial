import { describe, expect, it } from 'vitest';
import {
	alreadyShown,
	newlyWritableConfirm,
	newlyWritableView,
	type NewlyWritableGroup
} from './newlyWritable';

const names = (n: number) => Array.from({ length: n }, (_, i) => `t${i + 1}`);
const group = (groupId: number, extra: Partial<NewlyWritableGroup> = {}): NewlyWritableGroup => ({
	groupId,
	connectionName: 'line1',
	groupName: `g${groupId}`,
	tags: ['start'],
	writeRoutes: ['rest', 'mcp'],
	...extra
});

describe('newlyWritableView', () => {
	it('増えるタグが無ければ何も出さない', () => {
		expect(newlyWritableView([], false)).toBeNull();
	});

	it('グループごとに名前と経路を出す', () => {
		expect(newlyWritableView([group(1, { tags: ['start', 'speed'] }), group(2)], false)).toEqual({
			title: 'ほかのアプリから書けるようになるタグ（3 件）',
			count: 3,
			groups: [
				{
					id: '["line1","g1"]',
					name: 'line1.g1',
					tags: 'start、speed',
					routes: '書込みに使える公開中の経路: REST・MCP'
				},
				{
					id: '["line1","g2"]',
					name: 'line1.g2',
					tags: 'start',
					routes: '書込みに使える公開中の経路: REST・MCP'
				}
			],
			hiddenGroups: 0,
			expandable: false
		});
	});

	it('経路が無ければ、今は書けないことを出す', () => {
		expect(newlyWritableView([group(1, { writeRoutes: [] })], false)?.groups[0].routes).toBe(
			'書込みに使える経路を公開していないので、今はどのアプリからも書けません。'
		);
	});

	it('名前が多ければ先頭だけ出し、開くと全部出す', () => {
		const many = [group(1, { tags: names(5000) })];
		const closed = newlyWritableView(many, false)!;
		expect(closed.title).toContain('5000 件');
		expect(closed.groups[0].tags).toBe('t1、t2、t3、t4、t5 ほか 4995 件');
		expect(closed.expandable).toBe(true);
		const open = newlyWritableView(many, true)!;
		expect(open.groups[0].tags.split('、')).toHaveLength(5000);
		expect(open.expandable).toBe(true);
	});

	it('グループが多ければ先頭だけ出し、開くと全部出す', () => {
		const many = [1, 2, 3, 4, 5].map((id) => group(id));
		const closed = newlyWritableView(many, false)!;
		expect(closed.groups.map((g) => g.name)).toEqual(['line1.g1', 'line1.g2', 'line1.g3']);
		expect(closed).toMatchObject({ hiddenGroups: 2, expandable: true });
		expect(newlyWritableView(many, true)).toMatchObject({ hiddenGroups: 0, expandable: true });
	});
});

describe('newlyWritableView: まだ ID の無いグループ（構成パッケージの取り込み）', () => {
	it('複数あっても、名前に「.」があっても、キーが重ならない', () => {
		const fresh = (connectionName: string, groupName: string) =>
			group(0, { groupId: null, connectionName, groupName });
		const view = newlyWritableView([fresh('a.b', 'c'), fresh('a', 'b.c'), fresh('a', 'd')], true)!;
		expect(new Set(view.groups.map((g) => g.id)).size).toBe(3);
	});
});

describe('newlyWritableConfirm', () => {
	it('増えるタグが無ければ確認は要らない', () => {
		expect(newlyWritableConfirm([])).toBeNull();
	});

	it('件数・グループ・名前・経路を出す', () => {
		expect(
			newlyWritableConfirm([group(1, { tags: ['start', 'speed'] }), group(2, { writeRoutes: [] })])
		).toEqual({
			title: 'ほかのアプリから書けるようになります',
			message: [
				'対象のタグ 3 件',
				'line1.g1\nstart、speed\n書込みに使える公開中の経路: REST・MCP',
				'line1.g2\nstart\n書込みに使える経路を公開していないので、今はどのアプリからも書けません。'
			].join('\n\n')
		});
	});

	it('名前とグループが多ければ、先頭だけと残りの件数を出す', () => {
		const groups = [1, 2, 3, 4, 5].map((id) => group(id, { tags: names(1000) }));
		const { message } = newlyWritableConfirm(groups)!;
		expect(message).toContain('対象のタグ 5000 件');
		expect(message).toContain('t5 ほか 995 件');
		expect(message).not.toContain('t6');
		expect(message).not.toContain('line1.g4');
		expect(message.endsWith('ほか 2 グループ')).toBe(true);
	});
});

describe('alreadyShown', () => {
	const shown = { groupId: 1, routes: ['mcp', 'rest'] as NewlyWritableGroup['writeRoutes'] };

	it('増えるタグが無いか、フォームに出していた経路と同じなら、確認しない', () => {
		expect(alreadyShown([], undefined)).toBe(true);
		expect(alreadyShown([], shown)).toBe(true);
		expect(alreadyShown([group(1)], shown)).toBe(true);
		expect(alreadyShown([group(1, { writeRoutes: [] })], { groupId: 1, routes: [] })).toBe(true);
	});

	it('出していなかった・グループが違う・経路が増えた・減った・入れ替わったら、確認する', () => {
		expect(alreadyShown([group(1)], undefined)).toBe(false);
		expect(alreadyShown([group(2)], shown)).toBe(false);
		for (const writeRoutes of [['rest', 'grpc', 'mcp'], ['rest'], ['rest', 'grpc'], []]) {
			const changed = { writeRoutes } as Partial<NewlyWritableGroup>;
			expect(alreadyShown([group(1, changed)], shown)).toBe(false);
		}
	});
});
