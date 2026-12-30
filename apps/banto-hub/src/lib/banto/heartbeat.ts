/**
 * #1502 段 2: 生存信号（`writeKind: 'heartbeat'`）の画面側の部品。
 * 設計は docs/hub/hub-heartbeat-write-design.md（§6.1 `GET /api/heartbeats`、§9 段 2）。
 *
 * - タグの編集: 種類で書けないタグでは生存信号を選べない（ほかの判断はサーバー）。
 * - 書込み監査: `action = 'heartbeat'` の行の読み方。
 * - `GET /api/heartbeats` の行の型と表示用の文言（クライアントは `writeAuditAdmin.ts`）。
 */
import type { TagWriteKind } from './tagRegistryAdmin';

export const WRITE_KIND_LABELS: Record<TagWriteKind, string> = {
	normal: '通常',
	heartbeat: '生存信号'
};

export const HEARTBEAT_HELP =
	'生存信号は API キーの単発の書込みだけです（1 秒に 2 回まで。成功は節目だけ監査に残します）。';

/** 種類で書けないタグ（`isNeverWritable`）は通常に揃える。ほかは選んだまま送り、サーバーが決める。 */
export function effectiveWriteKind(neverWritable: boolean, writeKind: TagWriteKind): TagWriteKind {
	return neverWritable ? 'normal' : writeKind;
}

/** フォームの注記を出すか（生存信号を選んだまま、種類で書けないタグになった）。 */
export function writeKindWillReset(neverWritable: boolean, writeKind: TagWriteKind): boolean {
	return neverWritable && writeKind === 'heartbeat';
}

/** 監査の `detail.reason`（節目。複数ならカンマ区切り）の文言。 */
const HEARTBEAT_REASON_LABELS: Record<string, string> = {
	first: '最初',
	recovered: '回復',
	writer_changed: '書き手の変化'
};

/**
 * 監査の行のアクションの文言。生存信号は節目の理由を添える（例: 生存信号（回復・書き手の変化））。
 * サーバーの `detail` は `{"reason":"first","target_changed":true}` や
 * `{"reason":"recovered,writer_changed"}` の形（書込み先の変化は reason ではなく別の真偽値）。
 */
export function heartbeatAuditLabel(action: string, detail: string | null): string | null {
	if (action !== 'heartbeat') return null;
	const parts: string[] = [];
	if (detail) {
		try {
			const parsed = JSON.parse(detail) as { reason?: unknown; target_changed?: unknown };
			if (typeof parsed.reason === 'string') {
				for (const key of parsed.reason.split(',')) {
					const label = HEARTBEAT_REASON_LABELS[key.trim()];
					if (label) parts.push(label);
				}
			}
			if (parsed.target_changed === true) parts.push('書込み先の変化');
		} catch {
			// 本文が JSON でない行は理由なしで出す。
		}
	}
	return parts.length > 0 ? `生存信号（${parts.join('・')}）` : '生存信号';
}

/** Mirrors `rest::heartbeats::HeartbeatEntry`（wire は camelCase）。 */
export interface HeartbeatEntry {
	tagId: number;
	externalName: string;
	target: 'plc' | 'simulator' | null;
	writer: { apiKeyId: number; name: string; prefix: string } | null;
	firstOkAt: string | null;
	lastOkAt: string | null;
	okCount: number;
	lastValue: number | null;
	lastFailure: { at: string; result: string; detail: string | null } | null;
	consecutiveFailures: number;
	secondsSinceLastOk: number | null;
}

export function targetLabel(target: HeartbeatEntry['target']): string {
	if (target === 'plc') return '実機';
	if (target === 'simulator') return '模擬';
	return '—';
}

/** 経過秒の文言（例: 3 秒前・2 分 5 秒前・1 時間 2 分前）。成功が無ければ「—」。 */
export function elapsedText(seconds: number | null): string {
	if (seconds === null || !Number.isFinite(seconds) || seconds < 0) return '—';
	const s = Math.floor(seconds);
	if (s < 60) return `${s} 秒前`;
	if (s < 3600) return `${Math.floor(s / 60)} 分 ${s % 60} 秒前`;
	return `${Math.floor(s / 3600)} 時間 ${Math.floor((s % 3600) / 60)} 分前`;
}

/** RFC 3339 の時刻を表示用に（読めなければそのまま。null は「—」）。 */
export function timeText(value: string | null): string {
	if (value === null) return '—';
	const date = new Date(value);
	return Number.isNaN(date.getTime()) ? value : date.toLocaleString('ja-JP');
}

export function writerText(writer: HeartbeatEntry['writer']): string {
	return writer ? `${writer.name}（${writer.prefix}）` : '—';
}

/** 取得時点の経過秒に、取得からの単調時計の経過を足す（サーバーの単調な秒数を使い、時計のずれを避ける）。 */
export function currentElapsedSeconds(
	secondsAtFetch: number | null,
	fetchedAtMs: number,
	nowMs: number
): number | null {
	if (secondsAtFetch === null) return null;
	return secondsAtFetch + Math.max(0, nowMs - fetchedAtMs) / 1000;
}

/** 生存信号の節の状態: 読み込み中 → 取得済み（直近の更新の失敗を持てる）／最初の取得の失敗。 */
export type HeartbeatSection =
	| { kind: 'loading' }
	| { kind: 'error'; message: string }
	| {
			kind: 'loaded';
			rows: HeartbeatEntry[];
			/** 単調時計（performance.now）での取得時刻。経過の進めに使う。 */
			fetchedAtMs: number;
			/** 表示用の壁時計（Date.now）での取得時刻。 */
			fetchedAtWall: number;
			/** 取得済みのあとの更新の失敗（成功で消える）。 */
			refreshError: string | null;
	  };

export type HeartbeatSectionEvent =
	| { type: 'ok'; rows: HeartbeatEntry[]; fetchedAtMs: number; fetchedAtWall: number }
	| { type: 'fail'; message: string };

export function reduceHeartbeatSection(
	state: HeartbeatSection,
	event: HeartbeatSectionEvent
): HeartbeatSection {
	if (event.type === 'ok') {
		return {
			kind: 'loaded',
			rows: event.rows,
			fetchedAtMs: event.fetchedAtMs,
			fetchedAtWall: event.fetchedAtWall,
			refreshError: null
		};
	}
	if (state.kind === 'loaded') return { ...state, refreshError: event.message };
	return { kind: 'error', message: event.message };
}

/** 更新に失敗したときの注記（前回の取得時刻つき）。 */
export function staleNoteText(fetchedAtWall: number): string {
	return `更新に失敗しました（前回の取得: ${fetchedClock(fetchedAtWall)}）`;
}

/** 「HH:MM:SS」。 */
export function fetchedClock(wallMs: number): string {
	return new Date(wallMs).toLocaleTimeString('ja-JP', { hour12: false });
}
