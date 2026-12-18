import { httpRequest, invokeCommand } from './tagRegistryAdmin';
import { getBantoMode } from './setup';

export interface AlarmFeedSettings {
	enabled: boolean;
	producer: string;
	baseUrl: string;
	caPem: string;
}

export interface AlarmFeed extends AlarmFeedSettings {
	hasKey: boolean;
	state: string;
	lastSuccessMs: number | null;
}

const states = new Map([
	['disabled', '停止中'],
	['connecting', '接続中'],
	['current', '同期済み'],
	['catching_up', '過去の警報を取り込み中'],
	['unavailable', '警報サーバーに接続できません'],
	['response_error', '警報サーバーの応答が不正です。履歴の取り込みを再試行します。'],
	['storage_error', '警報履歴の保存先を読み書きできません'],
	['auth_error', '認証に失敗しました。API キーと権限を確認してください。'],
	['config_error', '接続設定を確認してください']
]);

export function alarmFeedState(state: string): string {
	return states.get(state) ?? '状態不明';
}

export function destinationChanged(saved: AlarmFeed, draft: AlarmFeedSettings): boolean {
	return (
		saved.producer !== draft.producer.trim() ||
		saved.baseUrl !== draft.baseUrl.trim() ||
		saved.caPem.trim() !== draft.caPem.trim()
	);
}

const path = '/api/alarm-feed';
export async function getAlarmFeed(): Promise<AlarmFeed> {
	if (getBantoMode() === 'tauri') return invokeCommand('get_alarm_feed');
	return httpRequest(path, { method: 'GET' });
}

export async function setAlarmFeed(draft: AlarmFeedSettings, key: string): Promise<AlarmFeed> {
	const input = {
		enabled: draft.enabled,
		producer: draft.producer.trim(),
		baseUrl: draft.baseUrl.trim(),
		caPem: draft.caPem.trim(),
		...(key.trim() ? { apiKey: key.trim() } : {})
	};
	if (getBantoMode() === 'tauri') return invokeCommand('set_alarm_feed', { input });
	return httpRequest(path, { method: 'PUT', body: input });
}
