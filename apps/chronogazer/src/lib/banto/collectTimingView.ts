/**
 * 「設定 → 収集」の「収集の遅れ」の表示の判定と文言（純関数）。
 * 値は `getCollectTiming`（`collectAdmin.ts`）のもの。名前は `collectNames.ts` の
 * 対応表で引き、引けないものはキーのまま出す。
 */
import type { CollectTiming, ReadoutState } from './collectAdmin';
import type { KeyNames } from './collectNames';

export const TIMING_EXPLANATION =
	'値はその接続の収集を始めてからのものです（接続の構成を変えると 0 に戻ります）。遅れは予定の時刻から読み始めるまでの時間です。遅れた回数は、境界（周期の半分と 500 ms の短い方）を超えた回数です。記録できなかった回数は、遅れのため欠測にした回数です（切断や書き込みの失敗による欠測は含みません）。';

export type TimingSeverity = 'missed' | 'late' | 'ok';

export function timingSeverity(
	timing: Pick<CollectTiming, 'skipped' | 'overCount'>
): TimingSeverity {
	if (timing.skipped > 0) return 'missed';
	return timing.overCount > 0 ? 'late' : 'ok';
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

export function collectTimingNote(state: ReadoutState, count: number): string {
	switch (state) {
		case 'notRunning':
			return '収集が動いていないため、収集の遅れはありません。';
		case 'unavailable':
			return '収集の遅れを読み取れませんでした。次の取得で読めることがあります。';
		case 'ready':
			return count === 0
				? '収集は動いていますが、収集グループは0件です。'
				: `${count}件の収集グループがあります。`;
	}
}

export interface TimingRow {
	key: string;
	connection: string;
	group: string;
	severity: TimingSeverity;
	timing: CollectTiming;
}

function groupId(key: string): number {
	return Number(key.slice(key.indexOf(':') + 1));
}

/** 表の行（グループ ID の順）。 */
export function timingRows(data: Record<string, CollectTiming>, names: KeyNames): TimingRow[] {
	return Object.entries(data)
		.sort(([a], [b]) => groupId(a) - groupId(b))
		.map(([key, timing]) => ({
			key,
			connection: names.get(timing.connectionKey) ?? timing.connectionKey,
			group: names.get(key) ?? key,
			severity: timingSeverity(timing),
			timing
		}));
}
