import { httpRequest, invokeCommand } from './tagRegistryAdmin';
import { getBantoMode } from './setup';
import type {
	Report,
	ReportKind,
	DailyReportTable,
	MonthlyReportTable,
	YearlyReportTable
} from './reportsAdmin';

export interface FinalTarget {
	reportId: number;
	kind: ReportKind;
	period: string;
}
export interface CompleteRequest extends FinalTarget {
	expectedRevision: number;
	expectedDefinitionRevision: number;
	reason: string;
	acceptMissing: boolean;
	confirmationId: string;
}
export interface FinalRow extends FinalTarget {
	name: string;
	/** 未完成の期限超過通知だけ 0。 */
	revision: number;
	definitionRevision: number;
	createdAtMs: number;
	changedAtMs: number | null;
	missing: boolean;
	automatic: boolean;
	/** 出力時点のデータフォルダからの相対パス。 */
	xlsxPath: string | null;
	xlsxError: string | null;
	message: string | null;
}
export interface FinalDetail {
	row: FinalRow;
	definition: Report;
	table: DailyReportTable | MonthlyReportTable | YearlyReportTable;
	changes: string[];
	reason: string | null;
}
export interface FinalStatus {
	definitionRevision: number;
	revision: number;
	canComplete: boolean;
	confirmationId: string | null;
	missingFields: string[];
	missing: boolean;
	message: string;
}

const root = '/api/report-finals';
function path(target: FinalTarget) {
	return `${root}/${target.reportId}/${target.kind}/${encodeURIComponent(target.period)}`;
}
export async function listFinals(
	filter: { reportId?: number; limit?: number; offset?: number } = {}
): Promise<FinalRow[]> {
	if (getBantoMode() === 'tauri') return invokeCommand('reports_finals_list', { filter });
	const query = new URLSearchParams();
	for (const [key, value] of Object.entries(filter))
		if (value !== undefined) query.set(key, String(value));
	return httpRequest(query.size ? `${root}?${query}` : root, { method: 'GET' });
}
export async function getFinal(target: FinalTarget, revision: number): Promise<FinalDetail> {
	if (getBantoMode() === 'tauri') return invokeCommand('reports_final_get', { target, revision });
	return httpRequest(`${path(target)}/${revision}`, { method: 'GET' });
}
export async function getFinalStatus(target: FinalTarget): Promise<FinalStatus> {
	if (getBantoMode() === 'tauri') return invokeCommand('reports_final_status', { target });
	return httpRequest(`${path(target)}/status`, { method: 'GET' });
}
export async function completeReport(request: CompleteRequest): Promise<FinalRow> {
	if (getBantoMode() === 'tauri') return invokeCommand('reports_complete', { request });
	return httpRequest(root, { method: 'POST', body: request });
}
