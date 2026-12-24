/**
 * 「状態」画面の「収集の遅れ」の表示の判定と文言（純関数）。
 * 値は `GET /api/collection/timing`（`hubStatus.ts`）のもの。
 */
import type { CollectionTimingGroup, CollectionTimingResponse } from './hubStatus';

export const TIMING_EXPLANATION =
	'値はその接続の収集を始めてからのものです（接続の構成を変えると 0 に戻ります）。遅れは予定の時刻から読み始めるまでの時間です。遅れた回数は、境界（周期の半分と 500 ms の短い方）を超えた回数です。記録できなかった回数は、遅れのため欠測にした回数です。';

/** 表示の状態。「読み込み中」「読めない」「収集していない」「0 件」を分ける。 */
export type TimingViewState = 'loading' | 'unreadable' | 'notRunning' | 'empty' | 'rows';

/** 一度でも読めていれば、失敗しても前の値を出す（いつの値かは `timingStaleNote`）。 */
export function timingView(
	data: CollectionTimingResponse | null,
	failed: boolean
): TimingViewState {
	if (data === null) return failed ? 'unreadable' : 'loading';
	if (!data.running) return 'notRunning';
	return data.groups.length === 0 ? 'empty' : 'rows';
}

export function timingStaleNote(readAt: number | null): string {
	const when = readAt === null ? '前に' : `${new Date(readAt).toLocaleString('ja-JP')} に`;
	return `収集の遅れを取得できていません。下の表示は${when}取得したもので、最新ではありません。`;
}

export type TimingSeverity = 'missed' | 'late' | 'ok';

export function timingSeverity(
	group: Pick<CollectionTimingGroup, 'skipped' | 'overCount'>
): TimingSeverity {
	if (group.skipped > 0) return 'missed';
	return group.overCount > 0 ? 'late' : 'ok';
}

export function timingSeverityLabel(severity: TimingSeverity): string {
	switch (severity) {
		case 'missed':
			return '警告: 記録できず';
		case 'late':
			return '注意: 遅れあり';
		case 'ok':
			return '遅れなし';
	}
}

export function timingGroupLabel(
	group: Pick<CollectionTimingGroup, 'groupId' | 'groupName'>
): string {
	return group.groupName ?? `グループ #${group.groupId}（登録なし）`;
}

export function timingConnectionLabel(
	group: Pick<CollectionTimingGroup, 'connectionId' | 'connectionName'>
): string {
	if (group.connectionName !== null) return group.connectionName;
	return group.connectionId === null ? '-' : `接続 #${group.connectionId}（登録なし）`;
}
