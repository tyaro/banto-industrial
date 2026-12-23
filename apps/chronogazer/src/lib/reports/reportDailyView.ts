/**
 * 日報の途中経過の画面（#1232 段 2c-2、docs/chronogazer/report-design.md §5.4・§5.5）の純粋な
 * ロジック。値の整形・欄の状態の表示・末尾の行の表示・日付の扱い・query の解釈・誤りの分類を
 * ここに置き、`routes/(app)/reports/daily/+page.svelte` に条件分岐を溜めない。
 *
 * - 値は丸めていない（API が丸める前の値を返す）。桁は項目の `decimals`、`on_time` は ms を
 *   `h:mm`（24 時間を超えうる）で出す。
 *   丸めは完成版の Excel の表示と同じにする（`formatOnTime`・`formatDecimal`）。
 * - 状態は文字の印でも区別する（色だけに頼らない）。`pending` は欠測ではなく「まだ」。
 * - 日付は `YYYY-MM-DD` の文字列のまま暦の計算をし（`Date.UTC`）、端末のタイムゾーンで日がずれない。
 */
import type {
	ComputedItem,
	ComputedPage,
	ReportCell,
	ReportCellState,
	ReportNote,
	ReportRowHead,
	ReportTailCell
} from '#lib/banto/reportsAdmin.js';

/** `decimals` が無い項目の既定の桁（平均・積算）。 */
export const DEFAULT_DECIMALS = 2;

export const PARTIAL_MARK = '＊';
export const EMPTY_TAIL_TEXT = '−';

/** 凡例（表の近くに出す）。 */
export const LEGEND: readonly { mark: string; text: string }[] = [
	{ mark: PARTIAL_MARK, text: '一部欠け（記録が区間の一部しか覆っていない）' },
	{ mark: '記録なし', text: 'その行の区間に記録が無い' },
	{ mark: 'まだ', text: '未到来の時間（欠測ではない）' },
	{ mark: '当てられない', text: '集計を当てられない（型・積算の設定）' },
	{ mark: EMPTY_TAIL_TEXT, text: '末尾の行で、出さない欄' }
];

// --- 値の整形 ----------------------------------------------------------------

/** 桁の既定（`null` → 2）。範囲外・非整数は 0〜6 に丸める。 */
export function resolveDecimals(decimals: number | null): number {
	if (decimals === null || !Number.isFinite(decimals)) return DEFAULT_DECIMALS;
	return Math.min(6, Math.max(0, Math.trunc(decimals)));
}

/**
 * ms → `h:mm`（24 時間を超えうる）。負・非有限は空。完成版の Excel の `[h]:mm` と同じく分は
 * 切り捨てる（2026-12-23 オーナー決定）。ただし Excel は秒を四捨五入してから切り捨てるので、
 * 22 分 59.5 秒からは `0:23`。ちょうど 0.5 秒の境目まで合わせるため、時と分は Excel の表示と
 * 一致することを確かめた順序の浮動小数点の演算で取り出す（式を整理しない）。
 */
export function formatOnTime(ms: number): string {
	if (!Number.isFinite(ms) || ms < 0) return '';
	// Excel と同じく、日の単位に直して半秒を足してから切り捨てる。
	const days = ms / 86_400_000 + 0.5 / 86_400;
	const h = Math.floor(days * 24);
	const hourOfDay = (days - Math.floor(days)) * 24;
	const m = Math.floor((hourOfDay - Math.floor(hourOfDay)) * 60);
	return `${h}:${String(m).padStart(2, '0')}`;
}

/**
 * 小数点以下 `decimals` 桁の文字。完成版の Excel と同じ丸め（2026-12-23 オーナー決定）:
 * 有効 15 桁の 10 進の表記にしてから、0 から遠い方へ四捨五入する（`toFixed` は 2 進の値で
 * 丸めるので使わない）。丸めて 0 になる負の値に `-` は付けない。指数の表記にはしない。
 */
export function formatDecimal(value: number, decimals: number): string {
	const [digits, exponent] = excelDigits(Math.abs(value));
	// 値を 10^-decimals を 1 とする整数にするとき、15 桁のうち残る桁の数。
	const keep = exponent + 1 + decimals;
	let scaled: string;
	if (keep >= digits.length) {
		scaled = digits + '0'.repeat(keep - digits.length);
	} else if (keep < 0) {
		scaled = '0';
	} else {
		const up = digits[keep] >= '5' ? 1n : 0n;
		scaled = String(BigInt(digits.slice(0, keep) || '0') + up);
	}
	scaled = scaled.replace(/^0+(?=\d)/, '').padStart(decimals + 1, '0');
	const sign = value < 0 && /[1-9]/.test(scaled) ? '-' : '';
	const point = scaled.length - decimals;
	return decimals === 0 ? sign + scaled : `${sign}${scaled.slice(0, point)}.${scaled.slice(point)}`;
}

/**
 * 0 以上の有限の値を Excel が表示に使う有効 15 桁にする。返すのは 15 桁の数字の列と、先頭の桁の
 * 10 の指数。2 進の値がちょうど 15 桁の間の半分のとき、Excel は切り捨てる（`toExponential(14)`
 * は切り上げる）ので、長い桁から自分で丸める。
 */
function excelDigits(value: number): [string, number] {
	const [mantissa, exponent] = value.toExponential(40).split('e');
	const all = mantissa.replace('.', '');
	const head = all.slice(0, 15);
	const rest = all.slice(15);
	if (rest <= '5'.padEnd(rest.length, '0')) return [head, Number(exponent)];
	const up = String(BigInt(head) + 1n);
	// 繰り上がって桁が増えたら、指数を 1 つ上げる。
	return [up.slice(0, 15), Number(exponent) + up.length - head.length];
}

/** 項目の集計・桁に従った値の文字。非有限（null・NaN・Infinity）は空。 */
export function formatValue(
	value: number | null,
	item: Pick<ComputedItem, 'aggregation' | 'decimals'>
): string {
	if (value === null || !Number.isFinite(value)) return '';
	if (item.aggregation === 'on_time') return formatOnTime(value);
	return formatDecimal(value, resolveDecimals(item.decimals));
}

// --- 欄の表示 ----------------------------------------------------------------

export interface CellView {
	/** 欄に出す文字（値・印）。 */
	text: string;
	/** 値の後ろ・単独の印（`＊` など）。 */
	mark: string;
	/** title / aria-label 用の説明。 */
	description: string;
	state: ReportCellState;
	/** 薄く出す（`pending`・`noRecord`・`notApplicable`）。 */
	muted: boolean;
}

export function cellView(cell: ReportCell, item: ComputedItem): CellView {
	const text = formatValue(cell.value, item);
	switch (cell.state) {
		case 'ok':
			return { text, mark: '', description: '', state: cell.state, muted: false };
		case 'partial':
			return {
				text,
				mark: PARTIAL_MARK,
				description: '一部欠け（記録が区間の一部しか覆っていません）',
				state: cell.state,
				muted: false
			};
		case 'noRecord':
			return {
				text: '',
				mark: '記録なし',
				description: '記録なし（この行の区間に記録がありません）',
				state: cell.state,
				muted: true
			};
		case 'pending':
			return {
				text: '',
				mark: 'まだ',
				description: 'まだ（この時間は来ていません。欠測ではありません）',
				state: cell.state,
				muted: true
			};
		case 'notApplicable':
		default:
			return {
				text: '',
				mark: '当てられない',
				description: '当てられない（この項目の集計を当てられません）',
				state: 'notApplicable',
				muted: true
			};
	}
}

export interface TailCellView {
	text: string;
	mark: string;
	description: string;
	muted: boolean;
}

/** 末尾の行の欄。`null`（出さない欄）・値なしは「−」、`outOfRange` は「計算の範囲外」。 */
export function tailCellView(
	cell: ReportTailCell | null,
	item: Pick<ComputedItem, 'aggregation' | 'decimals'>
): TailCellView {
	if (cell === null) {
		return { text: EMPTY_TAIL_TEXT, mark: '', description: '出さない欄', muted: true };
	}
	if (cell.outOfRange) {
		return {
			text: '',
			mark: '計算の範囲外',
			description: '計算の範囲外（値が表せません）',
			muted: true
		};
	}
	const text = formatValue(cell.value, item);
	if (text === '') {
		return { text: EMPTY_TAIL_TEXT, mark: '', description: '値なし', muted: true };
	}
	return cell.incomplete
		? {
				text,
				mark: PARTIAL_MARK,
				description: '欠測の行があります（一部欠け・記録なしを含む）',
				muted: false
			}
		: { text, mark: '', description: '', muted: false };
}

/**
 * 日報の行見出しの並び（完成版の Excel と同じ規則）。全部の行が正時（`localTime` の無い古い
 * 完成版も含む）なら `0 時`…、1 行でも端数があれば全部の行を `08:30` の形にする。最初の行より
 * 後の日付の行には「翌 」を付ける。夏時間の終わりの日のように同じ見出しが 2 回出るときは
 * 「（1 回目）」「（2 回目）」を付ける。行は時刻の順に並ぶ。
 */
export function rowLabels(
	rows: Pick<ReportRowHead, 'localHour' | 'localTime' | 'localDate'>[]
): string[] {
	const byTime = rows.some((r) => r.localTime !== undefined && !r.localTime.endsWith(':00'));
	const firstDate = rows[0]?.localDate;
	const labels = rows.map((r) => {
		const label = byTime && r.localTime !== undefined ? r.localTime : `${r.localHour} 時`;
		const next = r.localDate !== undefined && firstDate !== undefined && r.localDate > firstDate;
		return next ? `翌 ${label}` : label;
	});
	const counts = new Map<string, number>();
	for (const label of labels) counts.set(label, (counts.get(label) ?? 0) + 1);
	const seen = new Map<string, number>();
	return labels.map((label) => {
		if ((counts.get(label) ?? 1) < 2) return label;
		const nth = (seen.get(label) ?? 0) + 1;
		seen.set(label, nth);
		return `${label}（${nth} 回目）`;
	});
}

export const TAIL_ROWS = [
	{ key: 'max', label: '最大' },
	{ key: 'min', label: '最小' },
	{ key: 'avg', label: '平均' },
	{ key: 'sum', label: '合計' }
] as const;

/** 項目の見出し（空なら「項目 n」）と単位。 */
export function itemHeading(item: ComputedItem, index: number): string {
	return item.heading.trim() === '' ? `項目 ${index + 1}` : item.heading;
}

/** 注記の一覧用の文。コアの `message` は項目名を含むので、ページの見出しだけを前に足す。 */
export function noteText(note: ReportNote, pages: ComputedPage[]): string {
	const heading = pages[note.page]?.heading?.trim();
	return heading ? `〔${heading}〕${note.message}` : note.message;
}

// --- 日付 --------------------------------------------------------------------

const DATE_RE = /^(\d{4})-(\d{2})-(\d{2})$/;

function pad(n: number, width: number): string {
	return String(n).padStart(width, '0');
}

/** `YYYY-MM-DD` が実在する日付なら `{y,m,d}`、でなければ `null`。 */
export function parseDate(
	raw: string | null | undefined
): { y: number; m: number; d: number } | null {
	if (typeof raw !== 'string') return null;
	const match = DATE_RE.exec(raw);
	if (!match) return null;
	const y = Number(match[1]);
	const m = Number(match[2]);
	const d = Number(match[3]);
	if (y < 1) return null;
	const probe = new Date(Date.UTC(2000, m - 1, d));
	probe.setUTCFullYear(y);
	if (probe.getUTCFullYear() !== y || probe.getUTCMonth() !== m - 1 || probe.getUTCDate() !== d) {
		return null;
	}
	return { y, m, d };
}

/** 端末のローカルの今日（`YYYY-MM-DD`）。 */
export function todayLocal(nowMs: number): string {
	const now = new Date(nowMs);
	return `${pad(now.getFullYear(), 4)}-${pad(now.getMonth() + 1, 2)}-${pad(now.getDate(), 2)}`;
}

/** `days` 日ずらした日付。不正なら `null`。 */
export function shiftDay(date: string, days: number): string | null {
	const parsed = parseDate(date);
	if (!parsed) return null;
	const t = new Date(Date.UTC(2000, parsed.m - 1, parsed.d + days));
	t.setUTCFullYear(parsed.y, parsed.m - 1, parsed.d + days);
	return `${pad(t.getUTCFullYear(), 4)}-${pad(t.getUTCMonth() + 1, 2)}-${pad(t.getUTCDate(), 2)}`;
}

/**
 * URL の日付 → 表示する日付。省略（`null`）のときだけ今日。空文字・形が違う・存在しない日は
 * 不正（今日にはしない）。
 */
export function resolveDailyDate(
	raw: string | null,
	nowMs: number
): { ok: true; date: string } | { ok: false; raw: string } {
	if (raw === null) return { ok: true, date: todayLocal(nowMs) };
	return parseDate(raw) ? { ok: true, date: raw } : { ok: false, raw };
}

// --- query -------------------------------------------------------------------

/** query の `id`（正の整数だけ）。無い・数でない・0 以下・小数は `null`。 */
export function parseReportId(raw: string | null): number | null {
	if (raw === null || !/^\d+$/.test(raw)) return null;
	const n = Number(raw);
	return Number.isSafeInteger(n) && n > 0 ? n : null;
}

/** `?id=…&date=…` */
export function dailyViewQuery(id: number, date: string): string {
	return `?id=${id}&date=${encodeURIComponent(date)}`;
}

// --- 誤り --------------------------------------------------------------------

export const DAILY_VIEW_FAILED_MESSAGE =
	'日報を読み込めませんでした。時間をおいて再読み込みしてください。';

export type DailyViewError =
	{ kind: 'notFound' } | { kind: 'invalid'; message: string } | { kind: 'failed'; message: string };

/** API の誤り → 404 / 422（サーバーの文言）/ それ以外（固定の文言）。 */
export function classifyDailyError(
	err: unknown,
	failedMessage = DAILY_VIEW_FAILED_MESSAGE
): DailyViewError {
	const body = (err as { body?: unknown } | null)?.body as
		{ kind?: unknown; field_errors?: unknown } | undefined;
	if (body && body.kind === 'not_found') return { kind: 'notFound' };
	if (body && body.kind === 'validation' && Array.isArray(body.field_errors)) {
		const texts = body.field_errors
			.map((fe) => (fe as { message?: unknown } | null)?.message)
			.filter((m): m is string => typeof m === 'string' && m.trim() !== '');
		if (texts.length > 0) return { kind: 'invalid', message: texts.join(' / ') };
	}
	return { kind: 'failed', message: failedMessage };
}
