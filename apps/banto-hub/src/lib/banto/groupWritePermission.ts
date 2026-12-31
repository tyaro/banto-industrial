/**
 * グループの書込みの許可（`/api/collection-groups/{id}/write-permission`）の型と、
 * 画面の表示・確認の文（docs/hub/hub-access-simplification-design.md §5.7）。
 */

/** 書込みを受ける外の経路。 */
export type WriteRoute = 'rest' | 'grpc' | 'mcp';

export interface PermissionTag {
	id: number;
	name: string;
}

export interface GroupWritePermission {
	groupId: number;
	writable: boolean;
	/** 保存した設定で書けるタグの全部が、稼働中の設定と一致しているか。 */
	applied: boolean;
	/** 保存の結果を確かめられず、サーバーがこのグループの書込みを止めているか。同じ値でも設定し直すと解ける。 */
	held: boolean;
	tagCount: number;
	/** 切り替えると書けるようになる（今が許可なら、書けなくなる）タグ。 */
	switchedTags: PermissionTag[];
	/** 「以前の設定で読み取り専用」のタグ。 */
	readOnlyTags: PermissionTag[];
	/** 生存信号のタグの名前。あれば許可を外せない。 */
	heartbeatTags: string[];
	writeRoutes: WriteRoute[];
	/** 確認した内容の値。PUT のヘッダに付ける。 */
	confirmation: string;
}

export const WRITE_PERMISSION_LABEL = 'ほかのアプリからの書込みを許可（読み書き可）';

const writeRouteLabels: Record<WriteRoute, string> = { rest: 'REST', grpc: 'gRPC', mcp: 'MCP' };

export function writePermissionStateLabel(writable: boolean): string {
	return writable ? '許可' : '読み取り専用';
}

/** 経路の名前の並び（`REST・MCP`）。無ければ空文字。 */
export function routeNames(routes: WriteRoute[]): string {
	return routes.map((route) => writeRouteLabels[route]).join('・');
}

export function routesLine(routes: WriteRoute[]): string {
	return routes.length === 0
		? '書込みに使える公開中の経路はありません。'
		: '書込みに使える公開中の経路: ' + routeNames(routes);
}

export const SHOWN_NAMES = 5;

/** 名前の並び。先頭だけ出し、残りは件数にする。 */
export function nameList(names: string[]): string {
	const shown = names.slice(0, SHOWN_NAMES).join('、');
	const rest = names.length - SHOWN_NAMES;
	return rest > 0 ? shown + ' ほか ' + rest + ' 件' : shown;
}

export interface PermissionConfirm {
	title: string;
	message: string;
	confirmLabel: string;
	danger: boolean;
}

/**
 * 許可を `writable` にする前の確認の見出し・本文・ボタン。`info` は変える前の内容。
 * 今と同じ値なら、止まったグループ（`held`）の設定し直し。
 */
export function writePermissionConfirm(
	groupName: string,
	info: GroupWritePermission,
	writable: boolean
): PermissionConfirm {
	const again = writable === info.writable;
	if (again && !writable) {
		return {
			title: '読み取り専用のまま設定し直しますか？',
			message: '「' + groupName + '」は読み取り専用のままです。',
			confirmLabel: '設定し直す',
			danger: false
		};
	}
	// 許可中の `switchedTags` は「外すと書けなくなる」= 設定し直すと書けるタグ。
	const tags = info.switchedTags;
	const change = again ? '書けるタグ' : writable ? '書けるようになるタグ' : '書けなくなるタグ';
	const lines = [
		tags.length === 0
			? '「' + groupName + '」で' + change + 'はありません。'
			: '「' +
				groupName +
				'」で' +
				change +
				' ' +
				tags.length +
				' 件\n' +
				nameList(tags.map((t) => t.name))
	];
	if (writable) {
		lines.push(routesLine(info.writeRoutes));
		if (info.readOnlyTags.length > 0) {
			lines.push(
				'「以前の設定で読み取り専用」のタグ ' +
					info.readOnlyTags.length +
					' 件は、読み取り専用のままです。'
			);
		}
	}
	return {
		title: again
			? 'ほかのアプリからの書込みを再開しますか？'
			: writable
				? 'ほかのアプリからの書込みを許可しますか？'
				: '読み取り専用にしますか？',
		message: lines.join('\n\n'),
		confirmLabel: again ? '再開する' : writable ? '許可する' : '読み取り専用にする',
		danger: !writable
	};
}

/** `tags`（`info.readOnlyTags` から選んだもの）の印を外す前の確認。 */
export function clearReadOnlyConfirm(
	groupName: string,
	info: GroupWritePermission,
	tags: PermissionTag[]
): PermissionConfirm {
	const change = info.writable ? '書けるようになるタグ' : 'グループの設定に合わせるタグ';
	return {
		title: 'グループの設定に合わせますか？',
		message: [
			'「' +
				groupName +
				'」で' +
				change +
				' ' +
				tags.length +
				' 件\n' +
				nameList(tags.map((t) => t.name)),
			info.writable
				? routesLine(info.writeRoutes)
				: '今は読み取り専用のままです。グループの書込みを許可すると、書けるようになります。',
			'この操作は元に戻せません。'
		].join('\n\n'),
		confirmLabel: '合わせる',
		danger: true
	};
}
