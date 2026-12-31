/**
 * タグの追加・編集・移動・CSV で、新しくほかのアプリから書けるようになるタグ
 * （docs/hub/hub-access-simplification-design.md §5.8）の型と、保存の前に見せる文。
 */
import { SHOWN_NAMES, nameList, routesLine, type WriteRoute } from './groupWritePermission';

export interface NewlyWritableGroup {
	/** 構成パッケージの取り込みで作るグループは `null`（まだ ID が無い。複数ありうる）。 */
	groupId: number | null;
	connectionName: string;
	groupName: string;
	tags: string[];
	/** 書込みに使える公開中の経路。 */
	writeRoutes: WriteRoute[];
}

/** 一括の口の dry run が成功したときに付く。 */
export interface NewlyWritable {
	/** 保存のヘッダに付ける値。 */
	confirmation: string;
	/** 増えるタグが無ければ空。 */
	groups: NewlyWritableGroup[];
}

/** 閉じているときに出すグループの数。 */
export const SHOWN_GROUPS = 3;

export interface NewlyWritableView {
	title: string;
	/** タグの件数。 */
	count: number;
	/** `id` は一覧のキー。 */
	groups: { id: string; name: string; tags: string; routes: string }[];
	/** 出していないグループの数。 */
	hiddenGroups: number;
	/** 閉じた形では出しきれない名前かグループがあるか。 */
	expandable: boolean;
}

/** 画面に出す内容。増えるタグが無ければ `null`。`all` なら全部のグループと名前を出す。 */
export function newlyWritableView(
	groups: NewlyWritableGroup[],
	all: boolean
): NewlyWritableView | null {
	const count = groups.reduce((sum, group) => sum + group.tags.length, 0);
	if (count === 0) return null;
	const shown = all ? groups : groups.slice(0, SHOWN_GROUPS);
	return {
		title: `ほかのアプリから書けるようになるタグ（${count} 件）`,
		count,
		groups: shown.map((group) => ({
			// 名前は `.` を含むことがあるので、つながずに組のまま区別する。
			id: JSON.stringify([group.connectionName, group.groupName]),
			name: `${group.connectionName}.${group.groupName}`,
			tags: all ? group.tags.join('、') : nameList(group.tags),
			routes:
				group.writeRoutes.length === 0
					? '書込みに使える経路を公開していないので、今はどのアプリからも書けません。'
					: routesLine(group.writeRoutes)
		})),
		hiddenGroups: groups.length - shown.length,
		expandable:
			groups.length > SHOWN_GROUPS || groups.some((group) => group.tags.length > SHOWN_NAMES)
	};
}

export interface NewlyWritableConfirm {
	title: string;
	message: string;
}

/** 保存の前の確認の見出しと本文（名前は先頭だけ）。増えるタグが無ければ `null`（確認は要らない）。 */
export function newlyWritableConfirm(groups: NewlyWritableGroup[]): NewlyWritableConfirm | null {
	const view = newlyWritableView(groups, false);
	if (view === null) return null;
	const parts = view.groups.map((g) => [g.name, g.tags, g.routes].join('\n'));
	if (view.hiddenGroups > 0) parts.push(`ほか ${view.hiddenGroups} グループ`);
	return {
		title: 'ほかのアプリから書けるようになります',
		message: [`対象のタグ ${view.count} 件`, ...parts].join('\n\n')
	};
}

/**
 * 1 件の追加で、書けるようになる内容がフォームに出していたもの（`shown`。出していなければ
 * `undefined`）と同じか。同じか、増えるタグが無ければ、確認を出さずに保存してよい。
 */
export function alreadyShown(
	groups: NewlyWritableGroup[],
	shown: { groupId: number; routes: WriteRoute[] } | undefined
): boolean {
	return groups.every(
		(g) =>
			g.groupId === shown?.groupId &&
			g.writeRoutes.length === shown.routes.length &&
			g.writeRoutes.every((route) => shown.routes.includes(route))
	);
}
