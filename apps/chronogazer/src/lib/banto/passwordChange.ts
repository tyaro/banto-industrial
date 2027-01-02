/**
 * パスワードの変更（設定の画面と、変更が必要な人の `routes/password-change`）で使う確かめ。
 */
import type { Identity } from '@banto/admin-core';

/** 変えるまで何もできない印があるか。値が無ければ無い扱い。 */
export function passwordChangeRequired(identity: Identity | null | undefined): boolean {
	return identity?.passwordChangeRequired === true;
}

/** 新しいパスワードを送れない理由。送れるなら `null`。ほかはサーバーが確かめる。 */
export function checkNewPassword(newPassword: string, confirmation: string): string | null {
	if (newPassword.length < 8) return 'パスワードは8文字以上で入力してください';
	if (newPassword !== confirmation) return 'パスワードが一致しません';
	return null;
}
