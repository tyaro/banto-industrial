/**
 * 帳票（日報・月報・年報）の定義（#1232 段 1b、docs/chronogazer/report-design.md §3・§9）の
 * API クライアント。`freeTrendsAdmin.ts` と同じ三環境分岐:
 *
 * - Tauri webview -> `invoke()` の `reports_*` コマンド（`apps/chronogazer/src-tauri/src/lib.rs`）。
 * - LAN ブラウザ（組み込みサーバー） -> `/api/reports[...]`
 *   （`apps/chronogazer/core/src/rest/reports.rs`）。
 *
 * 閲覧は viewer 以上、編集は editor 以上。更新は全項目置換で、`expectedRevision` が必須
 * （省略・古い版は `409` = `isRevisionConflict`）。型は `chronogazer_core::reports` と 1:1（camelCase）。
 */
import { httpRequest, invokeCommand } from './tagRegistryAdmin';
import { getBantoMode } from './setup';

export type ReportKind = 'daily' | 'monthly' | 'yearly';
export type ReportAggregation = 'average' | 'integral' | 'on_time';

/** Mirrors `chronogazer_core::reports::ReportItem`. */
export interface ReportItem {
	tagId: number;
	heading: string | null;
	aggregation: ReportAggregation;
	unit: string | null;
	decimals: number | null;
	tailMax: boolean;
	tailMin: boolean;
	tailAvg: boolean;
	tailSum: boolean;
}

/** Mirrors `chronogazer_core::reports::ReportPage`. */
export interface ReportPage {
	heading: string | null;
	items: ReportItem[];
}

/** Mirrors `chronogazer_core::reports::Report`. */
export interface Report {
	id: number;
	name: string;
	kind: ReportKind;
	enabled: boolean;
	title: string | null;
	stampLabels: string[];
	fiscalYearStartMonth: number | null;
	pages: ReportPage[];
	revision: number;
	createdAt: string;
	updatedAt: string;
}

/** Mirrors `chronogazer_core::reports::ReportSummary`（一覧の 1 行）。 */
export interface ReportSummary {
	id: number;
	name: string;
	kind: ReportKind;
	enabled: boolean;
	title: string | null;
	revision: number;
	pageCount: number;
	itemCount: number;
	updatedAt: string;
}

/** Mirrors `chronogazer_core::reports::ReportItemPayload`（末尾の印は省略 = 集計の種類の既定）。 */
export interface ReportItemInput {
	tagId: number;
	heading?: string | null;
	aggregation: ReportAggregation;
	unit?: string | null;
	decimals?: number | null;
	tailMax?: boolean | null;
	tailMin?: boolean | null;
	tailAvg?: boolean | null;
	tailSum?: boolean | null;
}

export interface ReportPageInput {
	heading?: string | null;
	items: ReportItemInput[];
}

/** Mirrors `chronogazer_core::reports::ReportPayload`（全項目置換）。 */
export interface ReportInput {
	name: string;
	kind: ReportKind;
	enabled?: boolean | null;
	title?: string | null;
	stampLabels: string[];
	fiscalYearStartMonth?: number | null;
	pages: ReportPageInput[];
	/** 更新のとき必須: 編集を始めたときの `revision`。作成では無視される。 */
	expectedRevision?: number;
}

export async function listReports(): Promise<ReportSummary[]> {
	if (getBantoMode() === 'tauri') return invokeCommand<ReportSummary[]>('reports_list');
	return httpRequest<ReportSummary[]>('/api/reports', { method: 'GET' });
}

export async function getReport(id: number): Promise<Report> {
	if (getBantoMode() === 'tauri') return invokeCommand<Report>('reports_get', { id });
	return httpRequest<Report>(`/api/reports/${id}`, { method: 'GET' });
}

export async function createReport(input: ReportInput): Promise<Report> {
	if (getBantoMode() === 'tauri') return invokeCommand<Report>('reports_create', { input });
	return httpRequest<Report>('/api/reports', { method: 'POST', body: input });
}

export async function updateReport(id: number, input: ReportInput): Promise<Report> {
	if (getBantoMode() === 'tauri') return invokeCommand<Report>('reports_update', { id, input });
	return httpRequest<Report>(`/api/reports/${id}`, { method: 'PUT', body: input });
}

export async function deleteReport(id: number): Promise<void> {
	if (getBantoMode() === 'tauri') {
		await invokeCommand<void>('reports_delete', { id });
		return;
	}
	await httpRequest<void>(`/api/reports/${id}`, { method: 'DELETE', expectNoContent: true });
}

/** 写し（名前だけ変えて定義を複製する。版は 1）。 */
export async function duplicateReport(id: number, name: string): Promise<Report> {
	const input = { name };
	if (getBantoMode() === 'tauri') {
		return invokeCommand<Report>('reports_duplicate', { id, input });
	}
	return httpRequest<Report>(`/api/reports/${id}/duplicate`, { method: 'POST', body: input });
}
