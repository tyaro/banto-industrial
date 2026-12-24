/**
 * 収集イベント・接続ごとの状態に出る内部キー（`conn:<id>` / `tag:<id>`）を、
 * 利用者が付けた名前に直す（#383 段階3 P5）。
 *
 * キーは収集エンジンの識別子（`banto-collect` の `ConnectionPlan::key` など）で、
 * 利用者には何のことか分からない。レジストリ（接続・収集グループ・タグの一覧）から
 * 名前を引く。**判断は純関数**（`buildKeyNames` / `resolveKeyLabel`）に出し、
 * `collectNames.test.ts` で固定する。
 *
 * - 名前が見つからないキー（削除された接続・タグのイベントなど）は**キーをそのまま
 *   出す**（落とさない・空にしない）。
 * - 同じ名前のタグが別のグループにあるときだけ、`名前（グループ名）` と区別する。
 * - 一覧を読めなかったときは、その部分だけ名前が無い（キーのまま）。名前の
 *   解決に失敗しても、イベントや状態の表示自体は止めない。
 */
import { listCollectionGroups, listPlcConnections, listTags } from './tagRegistryAdmin';

/** キー（`conn:<id>` / `grp:<id>` / `tag:<id>`、`grp-conn:<id>` はグループの接続）→ 表示名。 */
export type KeyNames = ReadonlyMap<string, string>;

interface Named {
	id: number;
	name: string;
}

export function buildKeyNames(input: {
	connections: readonly Named[];
	groups: readonly (Named & { plcConnectionId?: number })[];
	tags: readonly (Named & { collectionGroupId: number })[];
}): Map<string, string> {
	const names = new Map<string, string>();
	for (const connection of input.connections) {
		names.set(`conn:${connection.id}`, connection.name);
	}
	const groupNames = new Map(input.groups.map((group) => [group.id, group.name]));
	const tagNameCount = new Map<string, number>();
	const connectionNames = new Map(input.connections.map((c) => [c.id, c.name]));
	for (const group of input.groups) {
		names.set(`grp:${group.id}`, group.name);
		// 収集の遅れの表の「接続」の列用: グループのキーから接続の名前を引く。
		const connectionName =
			group.plcConnectionId === undefined ? undefined : connectionNames.get(group.plcConnectionId);
		if (connectionName !== undefined) names.set(`grp-conn:${group.id}`, connectionName);
	}
	for (const tag of input.tags) {
		tagNameCount.set(tag.name, (tagNameCount.get(tag.name) ?? 0) + 1);
	}
	for (const tag of input.tags) {
		const groupName = groupNames.get(tag.collectionGroupId);
		const ambiguous = (tagNameCount.get(tag.name) ?? 0) > 1;
		names.set(`tag:${tag.id}`, ambiguous && groupName ? `${tag.name}（${groupName}）` : tag.name);
	}
	return names;
}

/** キーの表示（純関数）。`null`（そのイベントに無い）は `-`、名前が無ければキーのまま。 */
export function resolveKeyLabel(key: string | null | undefined, names: KeyNames): string {
	if (key === null || key === undefined) return '-';
	return names.get(key) ?? key;
}

/**
 * 名前の読み込みの競合を防ぐ（最後に始めた読み込みの結果だけを反映する）。
 * 読み込みが重なると（開いたときと操作の後など）、遅く返った古い結果が新しい結果を
 * 上書きしてしまうため、始めるたびに世代を進め、返ったときに世代が違えば捨てる。
 * `load` は注入できる（テスト用）。
 */
export function createKeyNamesRefresher(
	apply: (names: Map<string, string>) => void,
	load: () => Promise<Map<string, string>> = loadKeyNames
): () => Promise<void> {
	let generation = 0;
	return async () => {
		generation += 1;
		const mine = generation;
		const names = await load();
		if (mine === generation) apply(names);
	};
}

/**
 * レジストリから名前を読む。一覧ごとに失敗を吸収する（読めなかった部分は空）。
 */
export async function loadKeyNames(): Promise<Map<string, string>> {
	const [connections, groups, tags] = await Promise.all([
		listPlcConnections().catch(() => []),
		listCollectionGroups().catch(() => []),
		listTags().catch(() => [])
	]);
	return buildKeyNames({ connections, groups, tags });
}
