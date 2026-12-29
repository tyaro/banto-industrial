/**
 * 「状態」画面の「収集の遅れ」の表示の判定と文言（純関数）。
 * 値は `GET /api/collection/timing`（`hubStatus.ts`）のもの。
 */
import type {
	CollectSaveStatus,
	CollectionTimingGroup,
	CollectionTimingResponse
} from './hubStatus';

export const TIMING_EXPLANATION =
	'値はその接続の収集を始めてからのものです（接続の構成を変えると 0 に戻ります）。遅れは予定の時刻から読み始めるまでの時間です。遅れた回数は、境界（周期の半分と 500 ms の短い方）を超えた回数です。記録できなかった回数は、遅れのため欠測にした回数です（切断や書き込みの失敗による欠測は含みません）。最大の応答時間は、読取りの応答を待った時間の最大です（読取りをしない接続は「－」）。';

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
	return group.connectionName ?? `接続 #${group.connectionId}（登録なし）`;
}

/** 「最大の応答時間」の欄。まだ読んでいない・読取りをしない・古い応答は「－」。 */
export function timingReadText(maxReadMs: number | null | undefined): string {
	return maxReadMs === null || maxReadMs === undefined ? '－' : `${maxReadMs} ms`;
}

/**
 * 最大の遅れの内訳の文と、見分け方の手がかり。最大の遅れが「遅れた」境界を超えた
 * グループだけに出す（内訳が無い・古い応答は `null`）。手がかりは目印で、断定しない。
 */
export function timingBreakdownText(
	group: Pick<CollectionTimingGroup, 'maxLateMs' | 'lateThresholdMs' | 'maxLateBreakdown'>
): string | null {
	const spent = group.maxLateBreakdown;
	const max = group.maxLateMs;
	if (!spent || max <= group.lateThresholdMs) return null;
	const text = `最大の遅れ ${max} ms の内訳: PLC の応答待ち ${spent.plcMs} ms、起きるのが遅れた ${spent.wakeMs} ms、そのほか ${spent.otherMs} ms`;
	const half = max / 2;
	if (spent.pcStallMs !== null && spent.pcStallMs >= half) {
		return `${text}。同じ時間帯に、PC 側の見張りが ${spent.pcStallMs} ms 遅れました。PC 側の可能性があります。`;
	}
	if (spent.runtimeStallMs >= half) {
		const seen = `${text}。同じ時間帯に、収集側の見張りが ${spent.runtimeStallMs} ms 遅れました`;
		return spent.pcStallMs === null
			? `${seen}（PC 側の見張りは測れませんでした）。収集の処理か PC 側の可能性があります。`
			: `${seen}（PC 側の見張りの遅れは ${spent.pcStallMs} ms）。収集の処理が詰まっていた可能性があります。`;
	}
	// PC の側を測れなかったときは、PLC か通信のせいとも見分けられない。
	if (spent.pcStallMs === null) {
		return `${text}。PC 側の見張りは測れなかったので、PC 側かどうかは分かりません。`;
	}
	if (spent.plcMs >= half) {
		return `${text}。同じ時間帯の見張り（PC と収集の処理）の遅れは最大 ${Math.max(spent.pcStallMs, spent.runtimeStallMs)} ms でした。PLC か通信の可能性があります。`;
	}
	return `${text}。`;
}

/** 「値の保存」の説明。 */
export const SAVE_EXPLANATION =
	'読み取った値を記録に書き込む処理の状態です（収集全体で 1 つ。収集を始めてからのもの）。未確定の行は、ふだんも少しあります。ここの数字だけでは、記録に欠けが無いとは言い切れません。';

export type SaveSeverity = 'lost' | 'late' | 'ok';

export interface SaveView {
	severity: SaveSeverity;
	/** 注意の文。問題が無ければ `null`。 */
	notice: string | null;
	/** 項目と値の組。 */
	items: { label: string; value: string }[];
}

/**
 * 値の保存の節。収集していない（`null`）・古い応答（項目が無い）は `null`（節を出さない）。
 * 記録に残らない行（捨てた・断られた）があれば強い知らせ、保存の遅れだけなら弱い注意。
 */
export function saveView(save: CollectSaveStatus | null | undefined): SaveView | null {
	if (!save) return null;
	const waitingLate = save.currentWaitMs !== null && save.currentWaitMs > save.lateThresholdMs;
	// 数えた事実だけを書く。未確定の行が残っている間は、欠けていないとは言えない。
	const pending =
		save.unsavedRows > 0 ? `未確定の ${save.unsavedRows} 行は、保存の完了を待っています。` : '';
	const none = `今までに捨てた行・断られた行は 0 です。${pending}`;
	let severity: SaveSeverity = 'ok';
	let notice: string | null = null;
	if (save.droppedRows > 0 || save.rejectedRows > 0) {
		severity = 'lost';
		notice = `警告: 記録できず。記録に残らなかった行があります（捨てた行 ${save.droppedRows}、断られた行 ${save.rejectedRows}）。`;
	} else if (waitingLate) {
		severity = 'late';
		notice = `注意: 値の保存が遅れています。${none}`;
	} else if (save.lateCount > 0) {
		severity = 'late';
		notice = `注意: 値の保存が遅れたことがあります。${none}`;
	}
	const wait = save.currentWaitMs === null ? 'なし' : `${save.currentWaitMs} ms`;
	return {
		severity,
		notice,
		items: [
			{ label: '未確定の行', value: `${save.unsavedRows} 行` },
			{ label: '書き込みが終わっていない行の待ち', value: wait },
			{ label: '最大の保存時間', value: `${save.maxSaveMs} ms` },
			{ label: '遅れた回数', value: `${save.lateCount} 回（${save.lateThresholdMs} ms 超）` },
			{ label: '捨てた行', value: `${save.droppedRows} 行` },
			{ label: '断られた行', value: `${save.rejectedRows} 行` }
		]
	};
}
