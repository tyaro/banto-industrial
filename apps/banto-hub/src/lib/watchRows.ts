/**
 * 見張りの窓の行（`WatchRowView`）を組み立てる（`/tags` と、別ウィンドウの `/panel/watch` が共有）。
 *
 * 値は**タグ ID で**持つ（`tagIdValueKey`。外部名の使い回しに惑わされない、#1254）。一覧に無い id は
 * 「確かめられないタグ」の行（値なし・「外す」だけ）。タグ一覧を読む前は、全部が「確かめられない」に
 * 見えるので行を出さない。
 */
import type { WatchRowView } from '#lib/components/WatchPanel.svelte';
import type { RowValue } from '#lib/banto/monitorValues.js';
import { tagIdValueKey } from '#lib/banto/monitorValues.js';
import type { CellDisplayMode } from '#lib/banto/monitorStreamView.js';
import { tagValueCell, tagValueTime } from '#lib/banto/tagValueCells.js';
import { buildExternalName } from '#lib/banto/tagDeleteImpact.js';
import type { TagStopReason } from '#lib/banto/tagStopReason.js';

export interface WatchRowTag {
	id: number;
	name: string;
	unit: string | null;
	collectionGroupId: number;
}

export interface WatchRowInput<T extends WatchRowTag> {
	/** 見張っている id（保存の順）。 */
	ids: readonly number[];
	/** タグ一覧を読み終えたか。 */
	loaded: boolean;
	tagById: ReadonlyMap<number, T>;
	/** 完全な外部名。 */
	nameOf: (tag: T) => string;
	values: ReadonlyMap<string, RowValue>;
	mode: CellDisplayMode;
	isFlashing: (key: string) => boolean;
	/** わざと止めている理由（`createTagStopReasonResolver`）。 */
	stopReasonOf: (tag: T) => TagStopReason | null;
}

export function buildWatchRowViews<T extends WatchRowTag>(input: WatchRowInput<T>): WatchRowView[] {
	if (!input.loaded) return [];
	return input.ids.map((id): WatchRowView => {
		const t = input.tagById.get(id);
		if (t === undefined) return { id, unverified: true };
		const key = tagIdValueKey(t.id);
		const cell = tagValueCell(input.values, key, t.unit, input.mode, input.stopReasonOf(t));
		return {
			id: t.id,
			name: input.nameOf(t),
			value: cell.value,
			qualityClass: cell.qualityClass,
			qualityLabel: cell.qualityLabel,
			qualityTitle: cell.qualityTitle,
			time: tagValueTime(input.values, key, input.mode),
			flashing: input.isFlashing(key)
		};
	});
}

/** `収集グループ id -> "{接続名}.{グループ名}"` から完全外部名を作る関数（組み立ては `buildExternalName` と同じ）。 */
export function externalNameResolver(
	connections: readonly { id: number; name: string }[],
	groups: readonly { id: number; name: string; plcConnectionId: number }[]
): (tag: WatchRowTag) => string {
	const connectionName = new Map(connections.map((c) => [c.id, c.name]));
	const group = new Map(groups.map((g) => [g.id, g]));
	return (tag) => {
		const g = group.get(tag.collectionGroupId);
		if (g === undefined) return buildExternalName('?', `#${tag.collectionGroupId}`, tag.name);
		return buildExternalName(connectionName.get(g.plcConnectionId) ?? '?', g.name, tag.name);
	};
}
