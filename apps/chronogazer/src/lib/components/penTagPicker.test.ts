import { describe, expect, it } from 'vitest';
import { EMPTY_PEN_STYLE } from '#lib/banto/displayGroupsAdmin.js';
import type { CollectionGroup, PlcConnection, Tag } from '#lib/banto/tagRegistryAdmin.js';
import {
	MAX_RESULT_ROWS,
	addBlocker,
	addableSelection,
	buildPickerCatalog,
	describePenTag,
	limitRows,
	penFromRow,
	rowMark,
	rowState,
	searchRows,
	type PickerCatalogInput
} from './penTagPicker';

function connection(id: number, name: string, protocol: string): PlcConnection {
	return {
		id,
		name,
		protocol,
		enabled: true,
		settings: {},
		simulation: false
	} as PlcConnection;
}

function group(id: number, name: string, plcConnectionId: number): CollectionGroup {
	return { id, name, plcConnectionId, periodMs: 1000, enabled: true } as CollectionGroup;
}

function tag(id: number, name: string, collectionGroupId: number, address = `D${id}`): Tag {
	return {
		id,
		name,
		collectionGroupId,
		address,
		dataType: 'f32',
		unit: 'degC',
		decimals: 1,
		enabled: true
	} as unknown as Tag;
}

const connections = [connection(1, 'PLC-A', 'slmp'), connection(2, 'PLC-B', 'modbus')];
const groups = [group(10, 'G1', 1), group(20, 'G2', 2)];

function input(overrides: Partial<PickerCatalogInput> = {}): PickerCatalogInput {
	return {
		connections,
		collectionGroups: groups,
		tags: [tag(1, 'Temp', 10), tag(2, 'Flow', 10), tag(3, 'Reg', 20, 'H100')],
		...overrides
	};
}

describe('buildPickerCatalog', () => {
	it('接続先 → 収集グループの木を作る（件数つき）', () => {
		const catalog = buildPickerCatalog(input());
		expect(catalog.nodes.map((n) => n.id)).toEqual(['rec:conn:1', 'rec:conn:2']);
		const first = catalog.nodes[0];
		expect(first.children?.map((c) => c.id)).toEqual(['rec:group:10']);
		expect(first.children?.[0].label).toBe('G1（2）');
		expect(catalog.nodes[1].children?.[0].label).toBe('G2（1）');
	});

	it('行は tagId で追加できる記録項目（名前順）', () => {
		const rows = buildPickerCatalog(input()).rowsByNode.get('rec:group:10') ?? [];
		expect(rows.map((r) => r.name)).toEqual(['Flow', 'Temp']);
		expect(rows[0].tagId).toBe(2);
		expect(rows[0].key).toBe('tag:2');
	});

	it('収集グループが 0 件の接続先にも空の children を渡す', () => {
		const catalog = buildPickerCatalog(
			input({ connections: [connections[0]], collectionGroups: [], tags: [] })
		);
		expect(catalog.nodes[0].children).toEqual([]);
	});
});

describe('行の状態・印・追加', () => {
	const catalog = buildPickerCatalog(input());
	const find = (key: string) => catalog.allRows.find((r) => r.key === key)!;

	it('追加済み（使用中のキー）・追加できる', () => {
		const used = new Set(['tag:1']);
		expect(rowState(find('tag:1'), used)).toEqual({ kind: 'added' });
		expect(rowState(find('tag:2'), used)).toEqual({ kind: 'addable' });
	});

	it('印: 追加済みだけ出す', () => {
		expect(rowMark(find('tag:1'), rowState(find('tag:1'), new Set(['tag:1'])))).toBe('追加済み');
		expect(rowMark(find('tag:1'), rowState(find('tag:1'), new Set()))).toBe('');
	});

	it('選択のうち追加できるものだけを、行の並びで返す', () => {
		const rows = catalog.rowsByNode.get('rec:group:10') ?? [];
		const selected = new Set(['tag:1', 'tag:2']);
		const result = addableSelection(rows, selected, new Set(['tag:1']));
		expect(result.map((r) => r.key)).toEqual(['tag:2']);
	});

	it('penFromRow: tagId のペンの下書きにする', () => {
		expect(penFromRow(find('tag:1'))).toEqual({
			tagId: 1,
			colorSlot: null,
			...EMPTY_PEN_STYLE
		});
	});
});

describe('検索と打ち切り', () => {
	const catalog = buildPickerCatalog(input());

	it('名前・アドレス・接続先・収集グループ・単位・型の部分一致（空白区切りは AND、大文字小文字を区別しない）', () => {
		expect(searchRows(catalog.allRows, '')).toEqual([]);
		expect(searchRows(catalog.allRows, 'temp').map((r) => r.name)).toEqual(['Temp']);
		expect(
			searchRows(catalog.allRows, 'plc-a g1')
				.map((r) => r.name)
				.sort()
		).toEqual(['Flow', 'Temp']);
		expect(searchRows(catalog.allRows, 'h100').map((r) => r.name)).toEqual(['Reg']);
		expect(searchRows(catalog.allRows, 'degc flow').map((r) => r.name)).toEqual(['Flow']);
		expect(searchRows(catalog.allRows, 'nomatch')).toEqual([]);
	});

	it('200 件で打ち切り、超えた分の件数を返す', () => {
		const many = Array.from({ length: 250 }, (_, i) => i);
		const limited = limitRows(many);
		expect(limited.shown).toHaveLength(MAX_RESULT_ROWS);
		expect(limited.hidden).toBe(50);
		expect(limitRows(many.slice(0, 200))).toEqual({ shown: many.slice(0, 200), hidden: 0 });
	});
});

describe('ペンの上限', () => {
	it('満杯・残りを超える選択は止め、収まれば null', () => {
		expect(addBlocker(1, 0, 8)).toContain('8 本まで');
		expect(addBlocker(3, 2, 8)).toContain('あと 2 本');
		expect(addBlocker(2, 2, 8)).toBeNull();
		expect(addBlocker(1, 5, 8)).toBeNull();
	});
});

describe('describePenTag', () => {
	const tagsById = new Map([[1, tag(1, 'Temp', 10)]]);
	it('記録項目・見つからない・未選択', () => {
		expect(describePenTag({ tagId: 1 }, tagsById, groups, connections)).toEqual({
			name: 'Temp',
			connection: 'PLC-A',
			group: 'G1'
		});
		expect(describePenTag({ tagId: 99 }, tagsById, groups, connections)?.name).toContain(
			'見つからない'
		);
		expect(describePenTag({ tagId: null }, tagsById, groups, connections)).toBeNull();
	});
});
