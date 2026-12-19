export interface Investigation {
	id: number;
	sourceId: string | null;
	requestId: number | null;
	correlationId: string;
	openedAt: string;
	result: string;
}
export interface CommandStatus {
	enabled: boolean;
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
