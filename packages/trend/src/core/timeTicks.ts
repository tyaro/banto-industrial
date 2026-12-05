/**
 * 時刻の軸の目盛り。
 *
 * 刻みは候補（1 秒〜7 日）から、隣のラベルが `minLabelPx` 以上離れる最小のものを選び、
 * **ローカル時刻**の区切りに揃える（1 日未満の刻みはその日のローカルの 0 時から数え、
 * 1 日はローカルの 0 時、7 日は月曜のローカルの 0 時）。日ごとに 0 時から数え直すので、
 * 夏時間のある時間帯でも各日の目盛りは 0 時から始まる。
 *
 * 刻みを固定する（`timeGrid` の `stepMs`）ときは、候補にある値だけを受け、罫線をその刻みで引く。
 * ラベルは隣が `minLabelPx` 未満にならないよう、刻みの倍数（候補）に間引く（間引いたラベルは
 * 罫線の部分集合）。罫線が `MIN_GRID_PX` 未満で並ぶ・数が上限を超える・候補に無い値のときは
 * 自動に戻し、理由を `fallback` で返す。
 *
 * ラベル: 1 分未満の刻みは `HH:mm:ss`、1 日未満は `HH:mm`、範囲がローカルの日を
 * またぐときは頭に `M/D ` を付ける。1 日以上の刻みは `M/D`。
 */

import { isValidRange, type TimeRange } from './range';

export interface TimeTick {
	tMs: number;
	label: string;
}

const SECOND = 1000;
const MINUTE = 60 * SECOND;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

/** 刻みの候補（小さい順）。1 日未満はどれも 1 日を割り切る。 */
export const TIME_TICK_STEPS_MS: readonly number[] = Object.freeze([
	SECOND,
	5 * SECOND,
	10 * SECOND,
	30 * SECOND,
	MINUTE,
	5 * MINUTE,
	10 * MINUTE,
	15 * MINUTE,
	30 * MINUTE,
	HOUR,
	2 * HOUR,
	3 * HOUR,
	6 * HOUR,
	12 * HOUR,
	DAY,
	7 * DAY
]);

/** 目盛りの数の上限（壊れた入力で巨大な配列を作らない）。 */
const MAX_TICKS = 500;

/** ラベルが `minLabelPx` 以上離れる最小の刻み。どれも足りなければ最大の刻み。 */
export function pickTimeStep(widthMs: number, plotWidthPx: number, minLabelPx = 80): number {
	const pxPerMs = plotWidthPx / widthMs;
	for (const step of TIME_TICK_STEPS_MS) {
		if (step * pxPerMs >= minLabelPx) return step;
	}
	return TIME_TICK_STEPS_MS[TIME_TICK_STEPS_MS.length - 1];
}

function localMidnight(tMs: number): number {
	const d = new Date(tMs);
	d.setHours(0, 0, 0, 0);
	return d.getTime();
}

/** ローカルの翌日の 0 時（夏時間で 23・25 時間の日も正しく進む）。 */
function nextLocalMidnight(midnightMs: number, days = 1): number {
	const d = new Date(midnightMs);
	d.setDate(d.getDate() + days);
	d.setHours(0, 0, 0, 0);
	return d.getTime();
}

const pad2 = (n: number) => String(n).padStart(2, '0');

function formatTick(tMs: number, stepMs: number, withDate: boolean): string {
	const d = new Date(tMs);
	const date = `${d.getMonth() + 1}/${d.getDate()}`;
	if (stepMs >= DAY) return date;
	let time = `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
	if (stepMs < MINUTE) time += `:${pad2(d.getSeconds())}`;
	return withDate ? `${date} ${time}` : time;
}

/** 刻み `step` に揃えた時刻（範囲の中。ローカルの区切り、数は `limit` まで、既定は MAX_TICKS）。 */
function alignedTimes(range: TimeRange, step: number, limit = MAX_TICKS): number[] {
	const { startMs, endMs } = range;
	const out: number[] = [];
	if (step < DAY) {
		let day = localMidnight(startMs);
		while (day <= endMs && out.length < limit) {
			const next = nextLocalMidnight(day);
			const first = Math.max(day, day + Math.ceil((startMs - day) / step) * step);
			for (let t = first; t < next && t <= endMs && out.length < limit; t += step) {
				if (t >= startMs) out.push(t);
			}
			day = next;
		}
	} else {
		const days = Math.round(step / DAY);
		let t = localMidnight(startMs);
		if (days === 7) {
			// 月曜に揃える（getDay: 0=日曜）。
			const dow = new Date(t).getDay();
			t = nextLocalMidnight(t, -((dow + 6) % 7));
		}
		while (t < startMs) t = nextLocalMidnight(t, days);
		while (t <= endMs && out.length < limit) {
			out.push(t);
			t = nextLocalMidnight(t, days);
		}
	}
	return out;
}

/** 範囲の目盛り。範囲が不正か、描画域の幅が正でなければ空。 */
export function timeTicks(range: TimeRange, plotWidthPx: number, minLabelPx = 80): TimeTick[] {
	if (!isValidRange(range) || !Number.isFinite(plotWidthPx) || plotWidthPx <= 0) return [];
	const minPx = Number.isFinite(minLabelPx) && minLabelPx > 0 ? minLabelPx : 80;
	const { startMs, endMs } = range;
	const step = pickTimeStep(endMs - startMs, plotWidthPx, minPx);
	const withDate = localMidnight(startMs) !== localMidnight(endMs - 1);
	return alignedTimes(range, step).map((tMs) => ({ tMs, label: formatTick(tMs, step, withDate) }));
}

export type TimeGridFallback = 'unsupported-step' | 'too-dense';

export interface TimeGrid {
	/** 縦の罫線の時刻（ms）。 */
	lines: number[];
	/** ラベルを付ける目盛り（lines の部分集合）。 */
	ticks: TimeTick[];
	/** 実際に使った罫線の刻み。 */
	stepMs: number;
	/** 実際に使ったラベルの刻み（stepMs の倍数。間引いていなければ stepMs と同じ）。 */
	labelStepMs: number;
	/** 指定された刻み（未指定は null）。 */
	requestedStepMs: number | null;
	/** 指定を使えず自動にしたときの理由。使えた・未指定なら null。 */
	fallback: TimeGridFallback | null;
}

/** 固定した刻みの罫線の間隔の下限（px）。これ未満なら自動に戻す。 */
export const MIN_GRID_PX = 4;

/**
 * 罫線とラベルの目盛り。`stepMs` が null・未指定なら自動（`timeTicks` と同じ）。
 * 範囲が不正か、描画域の幅が正でなければ空。
 */
export function timeGrid(
	range: TimeRange,
	plotWidthPx: number,
	opts: { minLabelPx?: number; stepMs?: number | null } = {}
): TimeGrid {
	const requested = opts.stepMs ?? null;
	if (!isValidRange(range) || !Number.isFinite(plotWidthPx) || plotWidthPx <= 0) {
		return {
			lines: [],
			ticks: [],
			stepMs: 0,
			labelStepMs: 0,
			requestedStepMs: requested,
			fallback: null
		};
	}
	const minPx =
		opts.minLabelPx !== undefined && Number.isFinite(opts.minLabelPx) && opts.minLabelPx > 0
			? opts.minLabelPx
			: 80;
	const { startMs, endMs } = range;
	const width = endMs - startMs;

	const auto = (fallback: TimeGridFallback | null): TimeGrid => {
		const step = pickTimeStep(width, plotWidthPx, minPx);
		const ticks = timeTicks(range, plotWidthPx, minPx);
		return {
			lines: ticks.map((t) => t.tMs),
			ticks,
			stepMs: step,
			labelStepMs: step,
			requestedStepMs: requested,
			fallback
		};
	};

	if (requested === null) return auto(null);
	if (!TIME_TICK_STEPS_MS.includes(requested)) return auto('unsupported-step');
	// 数と間隔は、実際に並べた罫線で判る（夏時間の日の 23 時間刻みも実際の間隔で見る）。
	const lines = alignedTimes(range, requested, MAX_TICKS + 1);
	if (lines.length > MAX_TICKS) return auto('too-dense');
	let minGap = Infinity;
	for (let i = 0; i + 1 < lines.length; i++) minGap = Math.min(minGap, lines[i + 1] - lines[i]);
	if (lines.length >= 2 && (minGap * plotWidthPx) / width < MIN_GRID_PX) return auto('too-dense');

	const candidates = TIME_TICK_STEPS_MS.filter((c) => c >= requested && c % requested === 0);
	const labelStep =
		candidates.find((c) => (c * plotWidthPx) / width >= minPx) ?? candidates[candidates.length - 1];
	const withDate = localMidnight(startMs) !== localMidnight(endMs - 1);
	return {
		lines,
		ticks: alignedTimes(range, labelStep).map((tMs) => ({
			tMs,
			label: formatTick(tMs, labelStep, withDate)
		})),
		stepMs: requested,
		labelStepMs: labelStep,
		requestedStepMs: requested,
		fallback: null
	};
}
