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

// --- 日報の計算（#1232 段 2c-1）-------------------------------------------------

export type ReportCellState = 'ok' | 'partial' | 'noRecord' | 'pending' | 'notApplicable';

/** Mirrors `chronogazer_core::reports::compute::ReportCell`. */
export interface ReportCell {
	/** 丸める前の値（`on_time` は ms）。空欄は `null`。 */
	value: number | null;
	state: ReportCellState;
	validMs: number;
}

/** Mirrors `TailCell`。`outOfRange` は値が `f64` で表せない（値なしとは別）。 */
export interface ReportTailCell {
	value: number | null;
	outOfRange: boolean;
	incomplete: boolean;
}

export interface ReportTail {
	max: ReportTailCell | null;
	min: ReportTailCell | null;
	avg: ReportTailCell | null;
	sum: ReportTailCell | null;
}

export interface ComputedItem {
	tagName?: string | null;
	tagId: number;
	heading: string;
	aggregation: ReportAggregation;
	unit: string | null;
	decimals: number | null;
	cells: ReportCell[];
	tail: ReportTail;
}

export interface ComputedPage {
	heading: string | null;
	items: ComputedItem[];
}

export interface ReportRowHead {
	startMs: number;
	endMs: number;
	localHour: number;
	/** 行の頭のローカルの時刻（`HH:MM`）。古い完成版には無い。 */
	localTime?: string;
	/** 行の頭のローカルの日付（`YYYY-MM-DD`）。古い完成版には無い。 */
	localDate?: string;
}

export type ReportNoteKind =
	'partial' | 'unitDiffers' | 'prevNotFound' | 'noIntegration' | 'tagMissing';

export interface ReportNote {
	page: number;
	item: number;
	kind: ReportNoteKind;
	row: number | null;
	percent: number | null;
	storedUnits: string[];
	message: string;
}

/** Mirrors `chronogazer_core::reports::compute::DailyReportTable`. */
export interface DailyReportTable {
	reportId: number;
	name: string;
	title: string;
	stampLabels: string[];
	revision: number;
	/** ローカルの日付（`YYYY-MM-DD`）。 */
	date: string;
	/**
	 * 期間の始まりと終わり（サーバーのローカルの `YYYY-MM-DD HH:MM`）。
	 * 欄の無い古い完成版では省かれる。
	 */
	periodStart?: string;
	periodEnd?: string;
	fromMs: number;
	toMs: number;
	utcOffsetMs: number;
	rows: ReportRowHead[];
	pages: ComputedPage[];
	notes: ReportNote[];
}

/** 日報の帳票 `id` の `date`（`YYYY-MM-DD`）の表。読めない元は 422（`date`）。 */
export async function getDailyReport(id: number, date: string): Promise<DailyReportTable> {
	if (getBantoMode() === 'tauri') {
		return invokeCommand<DailyReportTable>('reports_daily', { id, date });
	}
	return httpRequest<DailyReportTable>(
		`/api/reports/${id}/daily?date=${encodeURIComponent(date)}`,
		{ method: 'GET' }
	);
}

// --- 月報・年報の計算（#1232 段 3b）---------------------------------------------

/** Mirrors `chronogazer_core::reports::compute::ReportDayRow`（月報の 1 行 = 1 日）。 */
export interface ReportDayRow {
	startMs: number;
	endMs: number;
	/** ローカルの日付（`YYYY-MM-DD`）。 */
	date: string;
	/** 曜日（0 = 日曜 … 6 = 土曜）。 */
	weekday: number;
}

/** Mirrors `chronogazer_core::reports::compute::MonthlyReportTable`。 */
export interface MonthlyReportTable {
	reportId: number;
	name: string;
	title: string;
	stampLabels: string[];
	revision: number;
	/** ローカルの年月（`YYYY-MM`）。 */
	month: string;
	/**
	 * 期間の始まりと終わり（サーバーのローカルの `YYYY-MM-DD HH:MM`）。
	 * 欄の無い古い完成版では省かれる。
	 */
	periodStart?: string;
	periodEnd?: string;
	fromMs: number;
	toMs: number;
	utcOffsetMs: number;
	/** 日の昇順（28〜31 行）。 */
	rows: ReportDayRow[];
	pages: ComputedPage[];
	notes: ReportNote[];
}

/** Mirrors `chronogazer_core::reports::compute::ReportMonthRow`（年報の 1 行 = 1 か月）。 */
export interface ReportMonthRow {
	startMs: number;
	endMs: number;
	/** ローカルの年（暦の年。年度をまたぐと変わる）。 */
	year: number;
	/** ローカルの月（1〜12）。 */
	month: number;
}

/** Mirrors `chronogazer_core::reports::compute::YearlyReportTable`。 */
export interface YearlyReportTable {
	reportId: number;
	name: string;
	title: string;
	stampLabels: string[];
	revision: number;
	/** 年度（始まりの月がある年）。 */
	fiscalYear: number;
	/** 年度の始まりの月（1〜12）。 */
	startMonth: number;
	/**
	 * 期間の始まりと終わり（サーバーのローカルの `YYYY-MM-DD HH:MM`）。
	 * 欄の無い古い完成版では省かれる。
	 */
	periodStart?: string;
	periodEnd?: string;
	fromMs: number;
	toMs: number;
	utcOffsetMs: number;
	/** 月の昇順（12 行）。 */
	rows: ReportMonthRow[];
	pages: ComputedPage[];
	notes: ReportNote[];
}

/** 月報の帳票 `id` の `month`（`YYYY-MM`）の表。読めない元は 422（`month`）。 */
export async function getMonthlyReport(id: number, month: string): Promise<MonthlyReportTable> {
	if (getBantoMode() === 'tauri') {
		return invokeCommand<MonthlyReportTable>('reports_monthly', { id, month });
	}
	return httpRequest<MonthlyReportTable>(
		`/api/reports/${id}/monthly?month=${encodeURIComponent(month)}`,
		{ method: 'GET' }
	);
}

/** 年報の帳票 `id` の `year` 年度（始まりの月がある年）の表。読めない元は 422（`year`）。 */
export async function getYearlyReport(id: number, year: number): Promise<YearlyReportTable> {
	if (getBantoMode() === 'tauri') {
		return invokeCommand<YearlyReportTable>('reports_yearly', { id, year });
	}
	return httpRequest<YearlyReportTable>(`/api/reports/${id}/yearly?year=${year}`, {
		method: 'GET'
	});
}
