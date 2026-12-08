/**
 * 帳票の定義の編集画面（`routes/(app)/reports/+page.svelte`、#1232 段 1b）の純関数。
 * 検証の本体はサーバー（`chronogazer_core::reports::validate_report`）の 1 か所で、ここは
 * 「選べるものだけ出す」ための既定・選択肢と、サーバーの誤りを欄に対応づける部分だけ。
 */
import type {
	Report,
	ReportAggregation,
	ReportInput,
	ReportItem,
	ReportKind
} from '#lib/banto/reportsAdmin.js';
import type { TagDataType } from '#lib/banto/tagRegistryAdmin.js';
import type { IntegrationKind } from '#lib/banto/tagIntegrationAdmin.js';

/** 1 ページの項目の上限（Rust の `MAX_ITEMS_PER_PAGE`）。 */
export const MAX_ITEMS_PER_PAGE = 20;
/** 帳票全体の項目の上限（Rust の `MAX_ITEMS_PER_REPORT`）。 */
export const MAX_ITEMS_PER_REPORT = 100;
/** 押印の欄の見出しの個数の上限（Rust の `MAX_STAMP_LABELS`）。 */
export const MAX_STAMP_LABELS = 6;
/** 年報の年度の始まりの月の既定（Rust の `DEFAULT_FISCAL_YEAR_START_MONTH`）。 */
export const DEFAULT_FISCAL_YEAR_START_MONTH = 4;
export const MAX_DECIMALS = 6;
export const MAX_NAME_CHARS = 100;
export const MAX_STAMP_LABEL_CHARS = 20;
export const MAX_UNIT_CHARS = 20;

export const KIND_OPTIONS: ReadonlyArray<{ value: ReportKind; label: string }> = [
	{ value: 'daily', label: '日報' },
	{ value: 'monthly', label: '月報' },
	{ value: 'yearly', label: '年報' }
];

export const AGGREGATION_LABELS: Record<ReportAggregation, string> = {
	average: '平均',
	integral: '積算',
	on_time: '1 だった時間'
};

export function kindLabel(kind: string): string {
	return KIND_OPTIONS.find((o) => o.value === kind)?.label ?? kind;
}

/** 一覧の「…を見る」リンク（途中経過の画面、#1232 段 3c）。未知の種類は日報。 */
export function viewLink(kind: string): {
	path: '/reports/daily' | '/reports/monthly' | '/reports/yearly';
	label: string;
} {
	switch (kind) {
		case 'monthly':
			return { path: '/reports/monthly', label: '月報を見る' };
		case 'yearly':
			return { path: '/reports/yearly', label: '年報を見る' };
		default:
			return { path: '/reports/daily', label: '日報を見る' };
	}
}

// --- 下書き ---------------------------------------------------------------

export interface ItemDraft {
	tagId: number | null;
	heading: string;
	aggregation: ReportAggregation;
	unit: string;
	decimals: number | null;
	tailMax: boolean;
	tailMin: boolean;
	tailAvg: boolean;
	tailSum: boolean;
}

export interface PageDraft {
	heading: string;
	items: ItemDraft[];
}

export interface ReportDraft {
	name: string;
	kind: ReportKind;
	enabled: boolean;
	title: string;
	stampLabels: string[];
	fiscalYearStartMonth: number | null;
	pages: PageDraft[];
}

/** 種類を変えたときの年度の始まりの月: 年報なら（今の値か）既定の 4、ほかは `null`。 */
export function fiscalMonthForKind(kind: ReportKind, current: number | null): number | null {
	return kind === 'yearly' ? (current ?? DEFAULT_FISCAL_YEAR_START_MONTH) : null;
}

export function emptyPage(): PageDraft {
	return { heading: '', items: [] };
}

/** 空の帳票の雛形（日報・有効・空のページ 1 つ）。 */
export function emptyDraft(): ReportDraft {
	return {
		name: '',
		kind: 'daily',
		enabled: true,
		title: '',
		stampLabels: [],
		fiscalYearStartMonth: null,
		pages: [emptyPage()]
	};
}

/** 末尾の行の印の既定: 平均は最大・最小・平均（合計なし）、積算と 1 だった時間は 4 つ全部。 */
export function tailDefaults(aggregation: ReportAggregation): {
	tailMax: boolean;
	tailMin: boolean;
	tailAvg: boolean;
	tailSum: boolean;
} {
	return aggregation === 'average'
		? { tailMax: true, tailMin: true, tailAvg: true, tailSum: false }
		: { tailMax: true, tailMin: true, tailAvg: true, tailSum: true };
}

/** 集計の種類を変えた項目（末尾の印を既定に戻し、1 だった時間は桁を持たない）。 */
export function withAggregation(item: ItemDraft, aggregation: ReportAggregation): ItemDraft {
	return {
		...item,
		aggregation,
		...tailDefaults(aggregation),
		decimals: aggregation === 'on_time' ? null : item.decimals
	};
}

/**
 * タグの型から選べる集計の種類。数値（bit 以外）は平均、bit は 1 だった時間。積算は、
 * 数値のタグで積算の設定が率かリングカウンタのときだけ。
 */
export function availableAggregations(
	dataType: TagDataType,
	integrationKind: IntegrationKind | undefined
): ReportAggregation[] {
	if (dataType === 'bit') return ['on_time'];
	const options: ReportAggregation[] = ['average'];
	if (integrationKind === 'rate' || integrationKind === 'ringCounter') options.push('integral');
	return options;
}

/** タグを選んだ直後の項目（その型で選べる最初の集計の種類を当てる。積算・1 だった時間は単位が必須なので空で出す）。 */
export function newItemFor(
	tagId: number,
	dataType: TagDataType,
	integrationKind: IntegrationKind | undefined
): ItemDraft {
	const aggregation = availableAggregations(dataType, integrationKind)[0];
	return {
		tagId,
		heading: '',
		aggregation,
		unit: '',
		decimals: null,
		...tailDefaults(aggregation)
	};
}

function blankToNull(text: string): string | null {
	const trimmed = text.trim();
	return trimmed === '' ? null : trimmed;
}

export function draftFromReport(report: Report): ReportDraft {
	return {
		name: report.name,
		kind: report.kind,
		enabled: report.enabled,
		title: report.title ?? '',
		stampLabels: [...report.stampLabels],
		fiscalYearStartMonth: report.fiscalYearStartMonth,
		pages: report.pages.map((page) => ({
			heading: page.heading ?? '',
			items: page.items.map((item: ReportItem) => ({
				tagId: item.tagId,
				heading: item.heading ?? '',
				aggregation: item.aggregation,
				unit: item.unit ?? '',
				decimals: item.decimals,
				tailMax: item.tailMax,
				tailMin: item.tailMin,
				tailAvg: item.tailAvg,
				tailSum: item.tailSum
			}))
		}))
	};
}

/** 送る本文（全項目置換）。`expectedRevision` は更新のときだけ渡す。タグ未選択の項目は先に `draftProblems` で止める。 */
export function draftToInput(draft: ReportDraft, expectedRevision?: number): ReportInput {
	return {
		name: draft.name.trim(),
		kind: draft.kind,
		enabled: draft.enabled,
		title: blankToNull(draft.title),
		stampLabels: draft.stampLabels.map((label) => label.trim()),
		fiscalYearStartMonth: fiscalMonthForKind(draft.kind, draft.fiscalYearStartMonth),
		pages: draft.pages.map((page) => ({
			heading: blankToNull(page.heading),
			items: page.items.map((item) => ({
				tagId: item.tagId ?? 0,
				heading: blankToNull(item.heading),
				aggregation: item.aggregation,
				unit: blankToNull(item.unit),
				decimals: item.aggregation === 'on_time' ? null : item.decimals,
				tailMax: item.tailMax,
				tailMin: item.tailMin,
				tailAvg: item.tailAvg,
				tailSum: item.tailSum
			}))
		})),
		...(expectedRevision === undefined ? {} : { expectedRevision })
	};
}

/** サーバーへ送る前に止める誤り（タグ未選択。そのほかはサーバーの検証に任せる）。 */
export function draftProblems(draft: ReportDraft): string[] {
	const problems: string[] = [];
	draft.pages.forEach((page, p) => {
		page.items.forEach((item, i) => {
			if (item.tagId === null) {
				problems.push(`ページ ${p + 1} の項目 ${i + 1} のタグを選んでください`);
			}
		});
	});
	return problems;
}

export function isDraftDirty(draft: ReportDraft, base: ReportDraft): boolean {
	return JSON.stringify(draft) !== JSON.stringify(base);
}

/** 409 の後の「最新を読み込む」に、変更の破棄の確認が要るか（未保存の変更があるとき）。 */
export function reloadNeedsConfirm(dirty: boolean): boolean {
	return dirty;
}

// --- 並べ替え・ページ間の移動 ------------------------------------------------

/** 配列の `index` を `delta` だけ動かした新しい配列（範囲外は同じ中身のコピー）。 */
export function moveWithin<T>(list: readonly T[], index: number, delta: -1 | 1): T[] {
	const next = [...list];
	const to = index + delta;
	if (index < 0 || index >= next.length || to < 0 || to >= next.length) return next;
	[next[index], next[to]] = [next[to], next[index]];
	return next;
}

/**
 * 項目をページ `from` の `index` から隣のページ `from + delta` の端（下へなら先頭、上へなら末尾）へ
 * 移す。移せない（端のページ・移し先が 1 ページの上限）ときは `null`。
 */
export function moveItemToPage(
	pages: readonly PageDraft[],
	from: number,
	index: number,
	delta: -1 | 1
): PageDraft[] | null {
	const to = from + delta;
	if (to < 0 || to >= pages.length || index < 0 || index >= pages[from].items.length) return null;
	if (pages[to].items.length >= MAX_ITEMS_PER_PAGE) return null;
	const next = pages.map((page) => ({ ...page, items: [...page.items] }));
	const [item] = next[from].items.splice(index, 1);
	if (delta === 1) next[to].items.unshift(item);
	else next[to].items.push(item);
	return next;
}

// --- 上限の数え上げ -----------------------------------------------------------

export interface LimitSummary {
	total: number;
	maxTotal: number;
	perPage: number[];
	maxPerPage: number;
	overTotal: boolean;
	overPages: number[];
}

export function limitSummary(pages: readonly PageDraft[]): LimitSummary {
	const perPage = pages.map((page) => page.items.length);
	const total = perPage.reduce((a, b) => a + b, 0);
	return {
		total,
		maxTotal: MAX_ITEMS_PER_REPORT,
		perPage,
		maxPerPage: MAX_ITEMS_PER_PAGE,
		overTotal: total > MAX_ITEMS_PER_REPORT,
		overPages: perPage.flatMap((count, p) => (count > MAX_ITEMS_PER_PAGE ? [p] : []))
	};
}

/** ページ `p` に項目を足せるか。 */
export function canAddItem(pages: readonly PageDraft[], p: number): boolean {
	const summary = limitSummary(pages);
	return summary.total < MAX_ITEMS_PER_REPORT && (summary.perPage[p] ?? 0) < MAX_ITEMS_PER_PAGE;
}

/** 項目を足せないときの理由（足せるなら `null`）。 */
export function addItemBlocker(pages: readonly PageDraft[], p: number): string | null {
	const summary = limitSummary(pages);
	if (summary.total >= MAX_ITEMS_PER_REPORT) {
		return `項目は帳票全体で ${MAX_ITEMS_PER_REPORT} 個までです`;
	}
	if ((summary.perPage[p] ?? 0) >= MAX_ITEMS_PER_PAGE) {
		return `項目は 1 ページに ${MAX_ITEMS_PER_PAGE} 個までです`;
	}
	return null;
}

// --- サーバーの誤りを欄に対応づける -------------------------------------------

export interface FieldErrorLike {
	field: string;
	message: string;
}

export interface MappedErrors {
	/** 帳票の欄: `name`・`kind`・`title`・`stampLabels`・`fiscalYearStartMonth`・`pages`・`expectedRevision`。 */
	report: Record<string, string[]>;
	/** 押印の欄の見出し（`stampLabels[n]`）。 */
	stamp: Record<number, string[]>;
	/** ページの欄（`pages[p].heading`・`pages[p].items`）。 */
	page: Record<number, { heading: string[]; items: string[] }>;
	/** 項目の欄（`pages[p].items[i].<leaf>`）。キーは {@link itemErrorKey}。 */
	item: Record<string, string[]>;
	/** どの欄にも対応づけられないもの。 */
	other: string[];
}

export function itemErrorKey(p: number, i: number, leaf: string): string {
	return `${p}.${i}.${leaf}`;
}

const REPORT_FIELDS = new Set([
	'name',
	'kind',
	'title',
	'stampLabels',
	'fiscalYearStartMonth',
	'pages',
	'expectedRevision'
]);
const STAMP_PATH = /^stampLabels\[(\d+)\]$/;
const PAGE_PATH = /^pages\[(\d+)\]\.(heading|items)$/;
const ITEM_PATH = /^pages\[(\d+)\]\.items\[(\d+)\]\.(\w+)$/;

export function mapFieldErrors(errors: readonly FieldErrorLike[]): MappedErrors {
	const mapped: MappedErrors = { report: {}, stamp: {}, page: {}, item: {}, other: [] };
	for (const { field, message } of errors) {
		let m: RegExpExecArray | null;
		if (REPORT_FIELDS.has(field)) {
			(mapped.report[field] ??= []).push(message);
		} else if ((m = STAMP_PATH.exec(field))) {
			(mapped.stamp[Number(m[1])] ??= []).push(message);
		} else if ((m = PAGE_PATH.exec(field))) {
			const entry = (mapped.page[Number(m[1])] ??= { heading: [], items: [] });
			entry[m[2] as 'heading' | 'items'].push(message);
		} else if ((m = ITEM_PATH.exec(field))) {
			(mapped.item[itemErrorKey(Number(m[1]), Number(m[2]), m[3])] ??= []).push(message);
		} else {
			mapped.other.push(message);
		}
	}
	return mapped;
}

export function emptyMappedErrors(): MappedErrors {
	return mapFieldErrors([]);
}

/** 欄にエラーが 1 つでもあるか（保存の帯の要約用）。 */
export function hasMappedErrors(errors: MappedErrors): boolean {
	return (
		Object.keys(errors.report).length > 0 ||
		Object.keys(errors.stamp).length > 0 ||
		Object.keys(errors.page).length > 0 ||
		Object.keys(errors.item).length > 0 ||
		errors.other.length > 0
	);
}
