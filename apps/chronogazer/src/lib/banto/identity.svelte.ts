/** 参加先はログインした人の属性ではなく、このアプリの設定。取得中・取得失敗時は
 * 自前のユーザー管理を表示しない。公開の status 以外に利用者一覧を問い合わせない。 */
import { getAuthProvider, parseUserManagement, type UserManagement } from '@banto/admin-core';
import { restJson } from './restJson';
import { getBantoMode } from './setup';

export const userSource = $state<{
	mode: 'loading' | 'local' | 'joined' | 'error';
	management?: UserManagement;
}>({ mode: 'loading' });

export async function readUserSource(): Promise<void> {
	userSource.mode = 'loading';
	userSource.management = undefined;
	try {
		const status =
			getBantoMode() === 'server'
				? await restJson<{ userManagement?: unknown }>('/api/auth/status', { method: 'GET' })
				: await getAuthProvider().status?.();
		if (!status) throw new Error();
		const management = parseUserManagement(status.userManagement);
		if (status.userManagement !== undefined && !management) throw new Error();
		userSource.management = management;
		userSource.mode = management ? 'joined' : 'local';
	} catch {
		userSource.mode = 'error';
	}
}
