/**
 * 月報・年報の途中経過の画面と、3 つの帳票の「進行中の行」の純粋なロジック（#1232 段 3c、
 * docs/chronogazer/report-design.md §5.2・§9）。月・年度の解釈と前後、行見出し、進行中の行の
 * 判定・割合・表示を置き、`ReportTableView.svelte` と各ルートに条件分岐を溜めない。
 *
 * - 進行中の行 = 今の時刻を含む行（`startMs <= now < endMs`）。サーバーは行全体を分母にするので
 *   たいてい「一部欠け」になり、収集の停止と取り違えやすい。**集計値とサーバーの規則は変えず**、
 *   画面で「途中」の印と経過した時間に対する記録の割合を見せる（欠けていないとは断定しない）。
 * - 「今」は表を受け取った時点の `Date.now()` を 1 度だけ取って持つ（再描画で変えない）。
 * - 月・年は文字列／整数のまま暦の計算をし、端末のタイムゾーンで日がずれない。
 */
import type {
	ComputedItem,
	ComputedPage,
	ReportCell,
	ReportNote,
	ReportMonthRow
} from '#lib/banto/reportsAdmin.js';
import { cellView, itemHeading, noteText, parseDate, type CellView } from './reportDailyView';

/** 計算時の全ページの列からタグを拾う。同じタグの別の集計列はまとめ、削除済みの列は除く。 */
export function reportNoteTagIds(pages: readonly ComputedPage[], notes: readonly ReportNote[]) {
	const missing = new Set(
		notes.filter((n) => n.kind === 'tagMissing').map((n) => pages[n.page]?.items[n.item]?.tagId)
	);
	const ids = new Set<number>();
	for (const page of pages) {
		for (const item of page.items) {
			if (!missing.has(item.tagId)) ids.add(item.tagId);
		}
	}
	return [...ids];
}

// --- 進行中の行 --------------------------------------------------------------

export const IN_PROGRESS_MARK = '途中';
export const IN_PROGRESS_NOTE_PREFIX = '〔進行中〕';

export type RowPhase = 'past' | 'current' | 'future';

/** 行の区間 `[startMs, endMs)` に対する今の位置。境ちょうど（`now === endMs`）は過去。 */
export function rowPhase(row: { startMs: number; endMs: number }, nowMs: number): RowPhase {
	if (nowMs < row.startMs) return 'future';
	if (nowMs >= row.endMs) return 'past';
	return 'current';
}

export function isInProgress(row: { startMs: number; endMs: number }, nowMs: number): boolean {
	return rowPhase(row, nowMs) === 'current';
}

/**
 * 経過した時間（`now − startMs`）に対する記録の割合（%）。100% で頭打ち・切り捨て。経過が 0 以下・
 * `validMs` が非有限・負なら `null`（割合は出さない）。
 */
export function progressPercent(validMs: number, startMs: number, nowMs: number): number | null {
	const elapsed = nowMs - startMs;
	if (!(elapsed > 0) || !Number.isFinite(validMs) || validMs < 0) return null;
	return Math.min(100, Math.floor((validMs / elapsed) * 100));
}

export interface ProgressCellView extends CellView {
	/** 印を小さい文字（語）で出す。 */
	word: boolean;
}

/**
 * 行ごとの欄の表示。進行中の行の `partial` だけ「途中」の印と進行中の説明にし、ほかの状態・
 * 過去・未来の行は `cellView` のまま。
 */
export function rowCellView(
	cell: ReportCell,
	item: ComputedItem,
	row: { startMs: number; endMs: number },
	nowMs: number
): ProgressCellView {
	const base = cellView(cell, item);
	if (cell.state === 'partial' && isInProgress(row, nowMs)) {
		const pct = progressPercent(cell.validMs, row.startMs, nowMs);
		return {
			...base,
			// 見える文字で割合も出す（タッチでは title が読めない）。出せなければ「途中」だけ。
			mark: pct === null ? IN_PROGRESS_MARK : `${IN_PROGRESS_MARK} ${pct}%`,
			description:
				pct === null
					? '進行中の行です'
					: `進行中の行です（経過した時間に対する記録の割合 ${pct}%）`,
			word: true
		};
	}
	return { ...base, word: base.text === '' };
}

export interface NoteView {
	text: string;
	/** 進行中の行の一部欠けの注記。 */
	inProgress: boolean;
}

/**
 * 進行中の行の一部欠けの注記の文。サーバーの文は行全体を分母にした割合なので、分母を取り違えない
 * ように**経過した時間に対する割合**を主にし、期間全体に対する割合（サーバーの `percent`）は分母を
 * 明記して添える。どちらも出せなければ「進行中です。」まで。
 */
export function inProgressNoteText(
	note: ReportNote,
	pages: ComputedPage[],
	row: { startMs: number },
	rowLabel: string,
	nowMs: number
): string {
	const page = pages[note.page];
	const pageHeading = page?.heading?.trim();
	const item = page?.items[note.item];
	const itemName = item ? itemHeading(item, note.item) : `項目 ${note.item + 1}`;
	const cell = note.row === null ? undefined : item?.cells[note.row];
	const elapsed = cell ? progressPercent(cell.validMs, row.startMs, nowMs) : null;
	const whole = note.percent;
	let tail = '';
	if (elapsed !== null && whole !== null) {
		tail = `経過した時間に対する記録の割合 ${elapsed}%（期間全体に対する割合 ${whole}%）`;
	} else if (elapsed !== null) {
		tail = `経過した時間に対する記録の割合 ${elapsed}%`;
	} else if (whole !== null) {
		tail = `期間全体に対する記録の割合 ${whole}%`;
	}
	const head = pageHeading ? `〔${pageHeading}〕` : '';
	return `${IN_PROGRESS_NOTE_PREFIX}${head}${itemName}の${rowLabel}は進行中です。${tail}`;
}

/**
 * 注記 1 件の表示。`partial` で `row` が進行中の行なら、経過した時間に対する割合を主にした文に
 * する（`inProgressNoteText`）。ほかはサーバーの文のまま。`labels` は行見出しの並び。
 */
export function noteView(
	note: ReportNote,
	pages: ComputedPage[],
	rows: { startMs: number; endMs: number }[],
	nowMs: number,
	labels: string[] = []
): NoteView {
	const row = note.row === null ? undefined : rows[note.row];
	if (
		note.row !== null &&
		note.kind === 'partial' &&
		row !== undefined &&
		isInProgress(row, nowMs)
	) {
		const label = labels[note.row] ?? `${note.row + 1} 行目`;
		return { text: inProgressNoteText(note, pages, row, label, nowMs), inProgress: true };
	}
	return { text: noteText(note, pages), inProgress: false };
}

/**
 * 年度の自動決定（`getReport` の応答）の後に年報へ遷移してよいか。応答を待つ間に画面を離れた・
 * 別の帳票へ移った・年度の指定が変わった（省略でなくなった等）なら遷移しない。
 */
export function shouldRedirectToFiscalYear(args: {
	pathname: string;
	expectedPathname: string;
	currentId: number | null;
	requestedId: number;
	/** 今の `year` の指定の種類。 */
	yearParamKind: 'omitted' | 'ok' | 'bad';
	/** 読みを始めたときの種類。 */
	startedYearParamKind: 'omitted' | 'ok' | 'bad';
}): boolean {
	const trim = (s: string): string => (s.length > 1 ? s.replace(/\/+$/, '') : s);
	return (
		trim(args.pathname) === trim(args.expectedPathname) &&
		args.currentId === args.requestedId &&
		args.yearParamKind === args.startedYearParamKind
	);
}

/** 凡例の「途中」の項目（表の凡例の末尾に足す）。 */
export const IN_PROGRESS_LEGEND: readonly { mark: string; text: string }[] = [
	{
		mark: `${IN_PROGRESS_MARK} NN%`,
		text: '進行中の行（NN% は経過した時間に対する記録の割合。期間全体に対する割合ではなく、欠けているとは限らない）'
	}
];

/** 末尾の行の「＊」の補足（進行中の行を含むときも付く）。 */
export const TAIL_MARK_NOTE = '末尾の行の＊は、進行中の行を含むときも付きます。';

// --- 月 ----------------------------------------------------------------------

/** API が受ける年の範囲（月報の年・年報の年度）。 */
export const MIN_YEAR = 1970;
export const MAX_YEAR = 9000;

const MONTH_RE = /^(\d{4})-(\d{2})$/;
const YEAR_RE = /^\d{4}$/;
const WEEKDAYS = '日月火水木金土';

function pad(n: number, width: number): string {
	return String(n).padStart(width, '0');
}

/** `YYYY-MM`（1970〜9000 年、1〜12 月）なら `{y,m}`、でなければ `null`。 */
export function parseMonth(raw: string | null | undefined): { y: number; m: number } | null {
	if (typeof raw !== 'string') return null;
	const match = MONTH_RE.exec(raw);
	if (!match) return null;
	const y = Number(match[1]);
	const m = Number(match[2]);
	if (y < MIN_YEAR || y > MAX_YEAR || m < 1 || m > 12) return null;
	return { y, m };
}

export function formatMonth(y: number, m: number): string {
	return `${pad(y, 4)}-${pad(m, 2)}`;
}

/** 端末のローカルの今月（`YYYY-MM`）。 */
export function currentMonthLocal(nowMs: number): string {
	const now = new Date(nowMs);
	return formatMonth(now.getFullYear(), now.getMonth() + 1);
}

/** `months` か月ずらした月（年またぎあり）。不正・範囲外は `null`。 */
export function shiftMonth(month: string, months: number): string | null {
	const parsed = parseMonth(month);
	if (!parsed) return null;
	const index = parsed.y * 12 + (parsed.m - 1) + months;
	const y = Math.floor(index / 12);
	const m = (index % 12) + 1;
	return parseMonth(formatMonth(y, m)) ? formatMonth(y, m) : null;
}

/** `month` の省略（`null`）だけ今月。空文字・形が違う・範囲外は不正。 */
export function resolveMonth(
	raw: string | null,
	nowMs: number
): { ok: true; month: string } | { ok: false; raw: string } {
	if (raw === null) return { ok: true, month: currentMonthLocal(nowMs) };
	return parseMonth(raw) ? { ok: true, month: raw } : { ok: false, raw };
}

export function monthlyViewQuery(id: number, month: string): string {
	return `?id=${id}&month=${encodeURIComponent(month)}`;
}

/** 月報の行見出し「1 日（月）」。日付が読めなければそのまま返す。 */
export function dayRowLabel(row: { date: string; weekday: number }): string {
	const parsed = parseDate(row.date);
	if (!parsed) return row.date;
	const w = WEEKDAYS[row.weekday];
	return w === undefined ? `${parsed.d} 日` : `${parsed.d} 日（${w}）`;
}

export function dayRowLabels(rows: { date: string; weekday: number }[]): string[] {
	return rows.map(dayRowLabel);
}

// --- 年度 --------------------------------------------------------------------

/** `YYYY`（4 桁、1970〜9000）なら年、でなければ `null`。 */
export function parseYear(raw: string | null | undefined): number | null {
	if (typeof raw !== 'string' || !YEAR_RE.test(raw)) return null;
	const y = Number(raw);
	return y >= MIN_YEAR && y <= MAX_YEAR ? y : null;
}

/** 今日（年・月）を含む年度（始まりの月がある年）。始まりの月 1 は暦年。 */
export function fiscalYearOf(year: number, month: number, startMonth: number): number {
	return month >= startMonth ? year : year - 1;
}

/** 端末のローカルの今日を含む年度。`startMonth` が 1〜12 でなければ 4。 */
export function currentFiscalYearLocal(nowMs: number, startMonth: number | null): number {
	const start =
		startMonth !== null && Number.isInteger(startMonth) && startMonth >= 1 && startMonth <= 12
			? startMonth
			: 4;
	const now = new Date(nowMs);
	return fiscalYearOf(now.getFullYear(), now.getMonth() + 1, start);
}

/** `years` 年ずらした年度。範囲外は `null`。 */
export function shiftYear(year: number, years: number): number | null {
	const next = year + years;
	return next >= MIN_YEAR && next <= MAX_YEAR ? next : null;
}

/** `year` の省略（`null`）は呼び出し側で定義を読んで決める。明示した不正（空・3 桁・範囲外）は不正。 */
export function resolveYearParam(
	raw: string | null
): { kind: 'omitted' } | { kind: 'ok'; year: number } | { kind: 'bad'; raw: string } {
	if (raw === null) return { kind: 'omitted' };
	const y = parseYear(raw);
	return y === null ? { kind: 'bad', raw } : { kind: 'ok', year: y };
}

export function yearlyViewQuery(id: number, year: number): string {
	return `?id=${id}&year=${year}`;
}

/** 年報の行見出し「2026 年 4 月」（年度をまたぐと年が変わる）。 */
export function monthRowLabel(row: Pick<ReportMonthRow, 'year' | 'month'>): string {
	return `${row.year} 年 ${row.month} 月`;
}

export function monthRowLabels(rows: Pick<ReportMonthRow, 'year' | 'month'>[]): string[] {
	return rows.map(monthRowLabel);
}

/** 「2026 年度（2026 年 4 月〜2027 年 3 月）」。行が無ければ年度だけ。 */
export function fiscalPeriodLabel(
	fiscalYear: number,
	rows: Pick<ReportMonthRow, 'year' | 'month'>[]
): string {
	const first = rows[0];
	const last = rows[rows.length - 1];
	if (!first || !last) return `${fiscalYear} 年度`;
	return `${fiscalYear} 年度（${monthRowLabel(first)}〜${monthRowLabel(last)}）`;
}

/**
 * 表題の下に出す期間（docs/chronogazer/report-day-boundary-design.md §6）。始まりも終わりも
 * 00:00 のときと、欄の無い古い完成版では `null`（Excel の `period_range` と同じ規則）。
 */
export function periodRangeLabel(table: { periodStart?: string; periodEnd?: string }) {
	const { periodStart, periodEnd } = table;
	if (!periodStart || !periodEnd) return null;
	if (periodStart.endsWith(' 00:00') && periodEnd.endsWith(' 00:00')) return null;
	return `${periodStart} 〜 ${periodEnd}`;
}
