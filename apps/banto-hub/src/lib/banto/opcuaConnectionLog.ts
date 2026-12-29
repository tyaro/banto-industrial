/**
 * OPC UA の直近の接続の記録（#1017、`GET /api/opcua-connections`、管理者のセッションだけ）。
 * 画面は `settings/OpcUaConnectionLog.svelte`、設計は docs/hub/opcua-security-design.md §4。
 *
 * 断った相手が送った利用者名は、秘密が入りうるので Hub が返さない。種類・理由は Hub の符号から文にし、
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
	/** 照合に通った API キーの名前（DB の値）。ほかは `null`。 */
	apiKeyName: string | null;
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
				) &&
				(event.apiKeyName === null || typeof event.apiKeyName === 'string')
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

/** Hub の照合（`opcua_keys.rs`）が返す理由。失効などの細かい別は監査ログにだけ出る。 */
const REASONS: Record<string, string> = {
	unknown_user:
		'キーは合っていますが、利用者名がキーの名前と違います。相手の利用者名を、キーの名前と大文字・小文字まで同じにしてください',
	wrong_password:
		'パスワードに入れた文字列が、どの API キーとも合いません。相手のパスワードに、キーの文字列を入れ直してください',
	not_permitted:
		'この API キーは使えません（失効・一時停止・期限切れか、スコープのある旧い方式）。新しいキーを発行して、相手の設定を替えてください',
	timed_out: 'API キーの照合が時間切れになりました。キーが正しいかは分かりません',
	internal: 'Hub の側の問題で API キーを照合できませんでした。キーが正しいかは分かりません'
};

/** 受け付け方か、断った理由。 */
export function detailLabel(event: ConnectionEvent): string {
	switch (event.kind) {
		case 'anonymous_accepted':
			return '匿名（利用者名なし）';
		case 'anonymous_rejected':
			return '匿名の接続は受けていません。相手の利用者名に API キーの名前、パスワードにキーの文字列を入れてください';
		case 'user_accepted':
			return event.apiKeyName === null
				? '利用者を確認しました'
				: `API キー「${event.apiKeyName}」で確認しました`;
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
