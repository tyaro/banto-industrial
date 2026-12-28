export interface Investigation {
	id: number;
	sourceId: string | null;
	requestId: number | null;
	correlationId: string;
	openedAt: string;
	result: string;
	content?: Content | null;
}
/** 重複のときの中身の区分。 */
export type Content = 'match' | 'mismatch' | 'unverified';
export interface CommandStatus {
	enabled: boolean;
	/** Hub の再起動と監査の障害の後に、受付を自動で戻す設定。 */
	autoResume: boolean;
	/** 停止を設定 DB に保存できていない。 */
	stopUnsaved: boolean;
	/** 監査の障害が直り、処理中の登録が終わると、Hub が受付を戻す予定。 */
	resumesAfterRecovery: boolean;
	unknownReplies: { resourceId: number; count: number; lastAt: string }[];
	inFlight: number;
	pending: number;
	unresolved: number;
	auditFailed: boolean;
	lastAuditFailureAt: string | null;
	slots: {
		kind: 'dataset' | 'command';
		capacity: number;
		inUse: number;
		waiting: number;
		timeouts: number;
	}[];
	investigations: Investigation[];
	recent: {
		id: number;
		at: string;
		correlationId: string;
		result: string;
		reason: string | null;
		resourceId: number;
		contractVersion: string;
		content?: Content | null;
		unknownReply?: boolean;
	}[];
	retention: { category: string; count: number; oldestAt: string | null }[];
}
export const outcomes: Record<string, string> = {
	pending: '保留中',
	success: '保存成功',
	failed: '失敗',
	duplicate: '重複',
	unknown: '結果不明'
};
export const auditCategories: Record<string, string> = {
	management: '管理変更',
	command: '登録実行',
	dataset: '照会・実行前の拒否'
};
export const comparisons = {
	match: '全項目一致',
	mismatch: '内容不一致',
	missing: '行なし',
	unavailable: '照合不能'
};
export const evidenceTypes = {
	audit: 'Hub の監査',
	database: '外部 DB',
	external: '外部の記録',
	none: '根拠なし'
};
export const resolutions = { stored: '保存確認', not_stored: '不成立確認', unprovable: '証明不能' };
export interface Resolution {
	transactionsEnded: boolean;
	resolution: keyof typeof resolutions;
	comparison: keyof typeof comparisons;
	evidence: keyof typeof evidenceTypes;
}
export function canResume(s: CommandStatus): boolean {
	return !s.enabled && !s.inFlight && !s.pending && !s.unresolved && !s.auditFailed;
}

export function resolutionProblem(result: string, input: Resolution): string {
	if (
		input.resolution === 'stored' &&
		(result !== 'success' || input.comparison !== 'match' || input.evidence !== 'audit')
	)
		return '保存確認には全項目の一致と、この要求の保存成功を示す Hub の監査が必要です。';
	if (
		input.resolution === 'not_stored' &&
		(result === 'success' ||
			!['missing', 'mismatch'].includes(input.comparison) ||
			!['database', 'external'].includes(input.evidence))
	)
		return '不成立確認には、成功監査がなく、外部 DB または外部の記録で行なし・内容不一致を確認したことが必要です。';
	return '';
}

export interface AcceptanceView {
	label: '確認できません' | '読込中' | '受付中' | '停止中';
	/** 状態の説明。複数当てはまるときは、大事なもの 1 つだけを出す。 */
	note: { text: string; alert: boolean } | null;
	/** 停止のボタンの文言。出さないときは null。 */
	stop: string | null;
}

/** 受付の状態の見せ方。取得できないときは、最後に取れた値を使わない。 */
export function acceptanceView(s: CommandStatus | null, loadFailed: boolean): AcceptanceView {
	const warn = (text: string) => ({ text, alert: true });
	const info = (text: string) => ({ text, alert: false });
	if (loadFailed)
		return {
			label: '確認できません',
			note: warn(
				'受付状態を確認できません。停止が保存されたかも確認できません。停止済みとみなして Hub を再起動しないでください。接続を確認し、状態を更新してください。'
			),
			stop: 'DB 登録受付を停止'
		};
	if (!s) return { label: '読込中', note: null, stop: null };

	let stop: string | null = null;
	if (s.enabled) stop = 'DB 登録受付を停止';
	// 停止を押すと「自動で戻す」が外れる。外れるものがあるときは、そう書く。
	else if (s.autoResume) stop = '停止を維持し、自動で戻さない';
	else if (s.auditFailed) stop = '停止を維持して監査を再試行';
	else if (s.stopUnsaved) stop = '停止を保存し直す';

	let note: AcceptanceView['note'];
	// 処理中の登録が無いのに監査保留が残るのは、待っても片付かない。
	const stuck = s.inFlight === 0 && s.pending > 0 && !s.auditFailed;
	if (s.stopUnsaved)
		note = warn(
			'停止を保存できていません。保存できるまで Hub を再起動すると、受付が戻ることがあります。Hub が自動で保存し直します。確実に止めるには専用キーを失効してください。'
		);
	else if (stuck)
		note = warn(
			'処理中の登録が無いのに監査保留が残っています。待っても片付きません。Hub を再起動すると片付きますが、その前に外部 DB の該当取引が終わったことを確かめてください。無人の送り直しを認めない定義の登録は、再起動の後に調査が必要になります。' +
				(s.autoResume
					? '「自動で戻す」が有効なので、再起動すると受付が戻ることがあります。' +
						(s.enabled
							? ''
							: '戻したくない場合は「停止を維持し、自動で戻さない」を選んでください。')
					: '')
		);
	else if (s.enabled)
		note = info(
			'Hub の再起動と監査の障害の後に、受付を自動で戻す設定 ・ ' +
				(s.autoResume ? 'する' : 'しない')
		);
	else if (s.resumesAfterRecovery)
		note = info(
			'監査の障害が直り、処理中の登録が終わると、自動で受付を戻します。戻したくない場合は「停止を維持し、自動で戻さない」を選んでください。'
		);
	else if (s.auditFailed)
		note = warn(
			'Hub が監査を書き直しています。直った後、管理者の再開が必要です。監査の保存先を確認してください。' +
				(s.autoResume
					? 'Hub を起動し直すと受付が戻ることがあります。戻したくない場合は「停止を維持し、自動で戻さない」を選んでください。'
					: '')
		);
	else if (s.autoResume)
		note = info(
			'いまは停止中ですが、次に Hub を起動すると受付が戻ります。戻したくない場合は「停止を維持し、自動で戻さない」を選んでください。'
		);
	else note = info('管理者が再開するまで停止したままです。');

	return { label: s.enabled ? '受付中' : '停止中', note, stop };
}

/**
 * 応答喪失の報告が失敗したときの知らせ。`status` は HTTP の番号で、通信できなければ
 * undefined。4xx は何も変えずに断る。それ以外（500 を含む）は、停止と調査の登録が
 * 保存されたかどうか分からない（保存の後の状態の読み直しだけが失敗しても 500 になる）。
 */
export function reportFailureText(status: number | undefined, detail: string): string {
	if (status !== undefined && status >= 400 && status < 500)
		return `この要求では何も変えていません。内容を確認して登録し直してください。（${detail}）`;
	return '停止と調査の登録を確認できませんでした。受付の状態と調査の一覧を確かめ、無ければ同じ送信元 ID と相関 ID で登録し直してください。同じ案件は 1 件にまとまります。';
}

export interface ReportedCase {
	sourceId: string;
	correlationId: string;
	requestId: number | null;
}
export interface ReportFailure extends ReportedCase {
	text: string;
}

/** `other` が失敗した報告と同じ案件か。失敗した方に要求 ID があれば、それも同じこと。 */
function covers(
	failure: ReportedCase,
	other: { sourceId: string | null; correlationId: string; requestId: number | null }
): boolean {
	return (
		failure.sourceId === other.sourceId &&
		failure.correlationId === other.correlationId &&
		(failure.requestId === null || failure.requestId === other.requestId)
	);
}

/** 失敗を足す。同じ送信元 ID・相関 ID の失敗は、新しい 1 件に置き換える。 */
export function addFailure(list: ReportFailure[], failure: ReportFailure): ReportFailure[] {
	return [
		...list.filter(
			(f) => f.sourceId !== failure.sourceId || f.correlationId !== failure.correlationId
		),
		failure
	];
}

/** 報告が成功した案件の失敗を外す。 */
export function clearReported(list: ReportFailure[], reported: ReportedCase): ReportFailure[] {
	return list.filter((f) => !covers(f, reported));
}

/** 失敗した報告を、状態の調査の一覧に載ったもの（`registered`）と残りに分ける。 */
export function splitRegistered(
	list: ReportFailure[],
	investigations: Investigation[]
): { remaining: ReportFailure[]; registered: ReportFailure[] } {
	const found = (f: ReportFailure) => investigations.some((i) => covers(f, i));
	return { remaining: list.filter((f) => !found(f)), registered: list.filter(found) };
}

export const contentNames: Record<Content, string> = {
	match: '一致',
	mismatch: '相違',
	unverified: '確認できず'
};

/** 保存結果の 1 行。理由、重複の中身、応答は結果不明の順に足す。 */
export function resultText(row: {
	result: string;
	reason?: string | null;
	content?: Content | null;
	unknownReply?: boolean;
}): string {
	return [
		outcomes[row.result] ?? row.result,
		row.reason,
		row.content ? '中身は' + (contentNames[row.content] ?? row.content) : '',
		row.unknownReply ? '応答は結果不明' : ''
	]
		.filter(Boolean)
		.join(' ・ ');
}

/**
 * 定義の名前。一覧をまだ読めていなければ番号だけを出す。一覧に無いのは、
 * 削除されたか、一覧を読んだ後に作られた定義。
 */
export function resourceLabel(
	id: number,
	resources: { id: number; name: string }[] | null
): string {
	if (!resources) return '#' + id;
	return resources.find((r) => r.id === id)?.name ?? '#' + id + '（一覧にない定義）';
}
