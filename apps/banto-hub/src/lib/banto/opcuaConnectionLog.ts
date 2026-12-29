/**
 * OPC UA の直近の接続の記録（#1017、`GET /api/opcua-connections`、管理者のセッションだけ）。
 * 画面は `settings/OpcUaConnectionLog.svelte`、設計は docs/hub/opcua-security-design.md §4。
 *
 * 相手が送った利用者名は、秘密が入りうるので Hub が返さない。種類・理由は Hub の符号から文にし、
 * 知らない符号も黙って消さずに出す。
 */
import { readAdminList } from './opcuaAdminFeed';
import type { OpcUaState } from './opcuaSettingsAdmin';

export type ConnectionLogState = OpcUaState | 'stopping';

export interface ConnectionEvent {
	at: number;
	outcome: 'accepted' | 'rejected' | 'unknown';
	kind: string;
	/** SecurityPolicy の名前。平文は `None`。 */
	securityPolicy: string;
	/** `None`・`Sign`・`SignAndEncrypt`。 */
	securityMode: string;
	reason: string | null;
}

export interface ConnectionLog {
	/** `running` でなければ記録は無い。`stopping` は停止を待つ途中。 */
	state: ConnectionLogState;
	capacity: number;
	/** 新しい順。 */
	events: ConnectionEvent[];
}

/** 初めに出す件数。 */
export const FIRST_SHOWN = 20;

export function readConnectionLog(signal?: AbortSignal): Promise<ConnectionLog> {
	return readAdminList<ConnectionLog>('/api/opcua-connections', isConnectionLog, signal);
}

/** 描画で例外にならない形か。日付にできない時刻は `toISOString` が例外を投げる。 */
function isConnectionLog(body: Partial<ConnectionLog>): boolean {
	return (
		typeof body.state === 'string' &&
		Array.isArray(body.events) &&
		body.events.every(
			(event: Partial<ConnectionEvent> | null) =>
				typeof event?.at === 'number' &&
				!Number.isNaN(new Date(event.at).getTime()) &&
				[event.outcome, event.kind, event.securityPolicy, event.securityMode].every(
					(value) => typeof value === 'string'
				)
		)
	);
}

/** 記録が 1 件も無いときの文。 */
export function emptyLogNote(state: ConnectionLogState): string {
	switch (state) {
		case 'running':
			return 'OPC UA が起動してから、記録した接続はありません。';
		case 'starting':
			return 'OPC UA の起動の途中なので、まだ記録はありません。';
		case 'stopping':
			return 'OPC UA を止めている途中なので、記録は読めません。';
		default:
			return 'OPC UA が動いていないので、記録はありません。';
	}
}

export function outcomeLabel(outcome: ConnectionEvent['outcome']): string {
	switch (outcome) {
		case 'accepted':
			return '受け付けた';
		case 'rejected':
			return '断った';
		default:
			return '結果不明';
	}
}

/** 接続の守り方と方式。 */
export function protectionLabel(event: ConnectionEvent): string {
	switch (event.securityMode) {
		case 'SignAndEncrypt':
			return `暗号化（${event.securityPolicy}）`;
		case 'Sign':
			return `署名だけ・値は暗号化なし（${event.securityPolicy}）`;
		case 'None':
			return '平文・暗号化なし';
		default:
			return `${event.securityMode}（${event.securityPolicy}）`;
	}
}

const REASONS: Record<string, string> = {
	unknown_user: '利用者名が登録されていません',
	wrong_password: 'パスワードが違います',
	not_permitted: 'この利用者には接続を許していません',
	timed_out: '利用者の確認が時間切れになりました',
	internal: 'Hub の中の問題で、利用者を確認できませんでした'
};

/** 受け付け方か、断った理由。 */
export function detailLabel(event: ConnectionEvent): string {
	switch (event.kind) {
		case 'anonymous_accepted':
			return '匿名（利用者名なし）';
		case 'anonymous_rejected':
			return '匿名の接続は受けていません';
		case 'user_accepted':
			return '利用者を確認しました';
		case 'user_rejected':
			return (
				REASONS[event.reason ?? ''] ?? `利用者の確認で断りました（${event.reason ?? '理由不明'}）`
			);
		case 'user_name_not_accepted':
			return '利用者名での接続は受けていません。相手の設定を匿名（Anonymous）にしてください';
		default:
			return `この画面が知らない種類の記録です（${event.kind}）`;
	}
}
