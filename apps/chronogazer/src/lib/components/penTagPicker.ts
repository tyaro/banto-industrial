/**
 * #1179 PR6b（docs/chronogazer/chronogazer-ui-improvement-proposal.md §4、2026-11-18）:
 * 「表示グループ」ページの右ペイン「タグ選択」（`PenTagPicker.svelte`）の判断を、
 * DOM に依存しない純関数に出したもの。unit test で確かめる。
 *
 * 設計の要点:
 * - ペンに割り当てるタグは、ChronoGazer の接続先 → 収集グループ → **登録済みの記録項目**
 *   （`tagId`）。
 * - **ツリーにタグを常時展開しない**。木は「接続先 → 収集グループ」までで、タグの行は
 *   選んだ収集グループのぶんか、検索の結果だけを描く（数万件でも重くならない）。
 *   検索の結果は {@link MAX_RESULT_ROWS} 件までで打ち切る。
 * - 行の状態は {@link rowState}: 追加できる / 追加済み（このグループのペンが使っている）。
 */
import type { TreeNode } from '@banto/tree-svelte';
import { EMPTY_PEN_STYLE, type PenStyle } from '#lib/banto/displayGroupsAdmin.js';
import type { CollectionGroup, PlcConnection, Tag } from '#lib/banto/tagRegistryAdmin.js';

/** 検索の結果に描く行の上限（超えた分は「ほか N 件」）。 */
export const MAX_RESULT_ROWS = 200;

export interface PickerCatalogInput {
	connections: readonly PlcConnection[];
	collectionGroups: readonly CollectionGroup[];
	tags: readonly Tag[];
}

export interface PickerRow {
	/** 重複判定のキー（`tag:<id>`、`groupsPageLogic.penKey` と同じ形）。 */
	key: string;
	name: string;
	/** 記録項目のアドレス。 */
	address: string;
	connection: string;
	group: string;
	unit: string | null;
	dataType: string;
	/** この行が属する収集グループのノード id。 */
	nodeId: string;
	/** ペンに割り当てる記録項目の id。 */
	tagId: number;
	/** 検索用（小文字）。 */
	search: string;
}

export type PickerNodeData = {
	kind: 'connection' | 'group';
	/** 収集グループのノードだけ: この id で {@link PickerCatalog.rowsByNode} を引く。 */
	rowsKey: string | null;
};

export interface PickerCatalog {
	nodes: TreeNode<PickerNodeData>[];
	rowsByNode: Map<string, PickerRow[]>;
	allRows: PickerRow[];
}

const collator = new Intl.Collator('ja');

function searchText(parts: readonly (string | null | undefined)[]): string {
	return parts.filter(Boolean).join(' ').toLowerCase();
}

/** タグ選択の材料（木・収集グループごとの行・全行）を作る。 */
export function buildPickerCatalog(input: PickerCatalogInput): PickerCatalog {
	const connectionById = new Map(input.connections.map((c) => [c.id, c]));
	const groupById = new Map(input.collectionGroups.map((g) => [g.id, g]));
	const rowsByNode = new Map<string, PickerRow[]>();
	const allRows: PickerRow[] = [];
	for (const tag of input.tags) {
		const group = groupById.get(tag.collectionGroupId);
		const connection = group ? connectionById.get(group.plcConnectionId) : undefined;
		if (!group || !connection) continue;
		const row: PickerRow = {
			key: `tag:${tag.id}`,
			name: tag.name,
			address: tag.address,
			connection: connection.name,
			group: group.name,
			unit: tag.unit,
			dataType: tag.dataType,
			nodeId: `rec:group:${group.id}`,
			tagId: tag.id,
			search: searchText([
				tag.name,
				tag.address,
				connection.name,
				group.name,
				tag.unit,
				tag.dataType
			])
		};
		allRows.push(row);
		const list = rowsByNode.get(row.nodeId);
		if (list) list.push(row);
		else rowsByNode.set(row.nodeId, [row]);
	}
	for (const list of rowsByNode.values()) {
		list.sort((a, b) => collator.compare(a.name, b.name));
	}

	// 接続先 → 収集グループ。
	const nodes: TreeNode<PickerNodeData>[] = input.connections.map((connection) => {
		const groups = input.collectionGroups.filter((g) => g.plcConnectionId === connection.id);
		return {
			id: `rec:conn:${connection.id}`,
			label: connection.name,
			data: { kind: 'connection', rowsKey: null },
			children: groups.map((group) => {
				const nodeId = `rec:group:${group.id}`;
				return {
					id: nodeId,
					label: `${group.name}（${rowsByNode.get(nodeId)?.length ?? 0}）`,
					data: { kind: 'group', rowsKey: nodeId }
				};
			})
		};
	});

	return { nodes, rowsByNode, allRows };
}

/** 行の状態。 */
export type RowState = { kind: 'addable' } | { kind: 'added' };

/** `used` = いま下書きのペンが使っているキー（置き換えのときは、置き換える本人のペンを除いておく）。 */
export function rowState(row: PickerRow, used: ReadonlySet<string>): RowState {
	return used.has(row.key) ? { kind: 'added' } : { kind: 'addable' };
}

/** 状態の列の文言（追加済みだけ印を出す）。 */
export function rowMark(_row: PickerRow, state: RowState): string {
	return state.kind === 'added' ? '追加済み' : '';
}

/** 検索（名前・アドレス・接続先・収集グループ・単位・型の部分一致、空白区切りは AND）。 */
export function searchRows(rows: readonly PickerRow[], query: string): PickerRow[] {
	const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
	if (words.length === 0) return [];
	return rows.filter((row) => words.every((word) => row.search.includes(word)));
}

/** 描く行を {@link MAX_RESULT_ROWS} 件までにする。 */
export function limitRows<T>(
	rows: readonly T[],
	limit: number = MAX_RESULT_ROWS
): { shown: T[]; hidden: number } {
	return rows.length <= limit
		? { shown: [...rows], hidden: 0 }
		: { shown: rows.slice(0, limit), hidden: rows.length - limit };
}

export function hiddenRowsMessage(hidden: number): string {
	return `ほか ${hidden} 件。検索を絞り込んでください`;
}

/**
 * 追加を止める理由（`null` なら追加できる）。`max` はペンの上限、`remaining` はあと何本
 * 足せるか。残りを超えるときは**一部だけ足さず**止める。
 */
export function addBlocker(count: number, remaining: number, max: number): string | null {
	if (remaining <= 0) {
		return `ペンは ${max} 本までです。追加するには、既存のペンを外してください。`;
	}
	if (count > remaining) {
		return `選んだ ${count} 件はあと ${remaining} 本を超えます。選択を減らしてください。`;
	}
	return null;
}

/** 選択（キーの集合）のうち、いま追加できる行を、並びのまま返す。 */
export function addableSelection(
	rows: readonly PickerRow[],
	selected: ReadonlySet<string>,
	used: ReadonlySet<string>
): PickerRow[] {
	return rows.filter((row) => selected.has(row.key) && rowState(row, used).kind === 'addable');
}

/** ペンの下書きに足す形（色は未指定）。 */
export function penFromRow(row: PickerRow): {
	tagId: number | null;
	colorSlot: null;
} & PenStyle {
	return { tagId: row.tagId, colorSlot: null, ...EMPTY_PEN_STYLE };
}

/** 右ペインの「今のタグ」の表示（名前・接続先・収集グループ）。 */
export interface PenTagSummary {
	name: string;
	connection: string | null;
	group: string | null;
}

export function describePenTag(
	pen: { tagId: number | null },
	tagsById: ReadonlyMap<number, Tag>,
	collectionGroups: readonly CollectionGroup[],
	connections: readonly PlcConnection[]
): PenTagSummary | null {
	if (pen.tagId === null) return null;
	const tag = tagsById.get(pen.tagId);
	if (!tag) {
		return { name: `（見つからないタグ ID ${pen.tagId}）`, connection: null, group: null };
	}
	const group = collectionGroups.find((g) => g.id === tag.collectionGroupId);
	const connection = group ? connections.find((c) => c.id === group.plcConnectionId) : undefined;
	return { name: tag.name, connection: connection?.name ?? null, group: group?.name ?? null };
}
