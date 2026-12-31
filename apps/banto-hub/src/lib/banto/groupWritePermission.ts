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

const SHOWN_NAMES = 5;

function nameList(tags: PermissionTag[]): string {
	const shown = tags
		.slice(0, SHOWN_NAMES)
		.map((t) => t.name)
		.join('、');
	const rest = tags.length - SHOWN_NAMES;
	return rest > 0 ? shown + ' ほか ' + rest + ' 件' : shown;
}

/** 切り替えの前の確認の見出し・本文・ボタン。`info` は切り替える前の内容。 */
export function writePermissionConfirm(
	groupName: string,
	info: GroupWritePermission
): { title: string; message: string; confirmLabel: string; danger: boolean } {
	const on = !info.writable;
	const tags = info.switchedTags;
	const change = on ? '書けるようになるタグ' : '書けなくなるタグ';
	const lines = [
		tags.length === 0
			? '「' + groupName + '」で' + change + 'はありません。'
			: '「' + groupName + '」で' + change + ' ' + tags.length + ' 件\n' + nameList(tags)
	];
	if (on) {
		lines.push(
			info.writeRoutes.length === 0
				? '書込みに使える公開中の経路はありません。'
				: '書込みに使える公開中の経路: ' +
						info.writeRoutes.map((route) => writeRouteLabels[route]).join('・')
		);
		if (info.readOnlyTags.length > 0) {
			lines.push(
				'「以前の設定で読み取り専用」のタグ ' +
					info.readOnlyTags.length +
					' 件は、読み取り専用のままです。'
			);
		}
	}
	return {
		title: on ? 'ほかのアプリからの書込みを許可しますか？' : '読み取り専用にしますか？',
		message: lines.join('\n\n'),
		confirmLabel: on ? '許可する' : '読み取り専用にする',
		danger: !on
	};
}
