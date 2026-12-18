import { expect, it } from 'vitest';
import { alarmFeedState } from './alarmFeed';

it('警報履歴の応答不整合と保存エラーを通信・認証エラーから区別する', () => {
	expect(alarmFeedState('response_error')).toBe(
		'警報サーバーの応答が不正です。履歴の取り込みを再試行します。'
	);
	expect(alarmFeedState('storage_error')).toBe('警報履歴の保存先を読み書きできません');
	expect(alarmFeedState('unavailable')).toBe('警報サーバーに接続できません');
	expect(alarmFeedState('auth_error')).toContain('認証に失敗');
});
