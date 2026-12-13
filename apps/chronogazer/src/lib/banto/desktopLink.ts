import type { IdentityLinkReading } from '@banto/admin-core';
import { invoke } from '@tauri-apps/api/core';
/** Tauri の標準 provider は auth_resolve の接続状態を読み出さない。
 * 同じ照合コマンドを使い、stale な判定で以前の警告を消さない。 */
export async function readDesktopLink(): Promise<IdentityLinkReading> {
	try {
		const answer = await invoke<{
			stale: boolean;
			identity?: {
				identityLink?: { state: 'verified' | 'unreachable'; verifiedSecondsAgo: number };
			} | null;
		}>('auth_resolve');
		if (answer.stale) throw new Error('セッションが変わりました');
		const link = answer.identity?.identityLink;
		return link
			? { status: link.state, verifiedSecondsAgo: link.verifiedSecondsAgo }
			: { status: 'none' };
	} catch (error) {
		if (
			typeof error === 'object' &&
			error !== null &&
			'kind' in error &&
			error.kind === 'identity_unverified'
		)
			return { status: 'unverified' };
		throw error;
	}
}
