import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { TrendData, TrendSeries } from './data';
import { bitMissingSpans, bitSpans } from './bitBands';
import { binAt } from './cursor';
import { envelopePath } from './geometry';
import type { TrendFetchRequest } from './loader';
import {
	boundaryKey,
	boundaryPlan,
	boundaryValuesFrom,
	createBoundaryLoader,
	estimateIntervalMs,
	hybridData,
	LIVE_GAP_RATIO,
	withTrueEnds,
	liveBinMs,
	liveBins,
	pruneBoundary,
	type BoundaryRequest
} from './hybrid';
import { EMPTY_LIVE_PEN, liveAppend, liveBreak, type LivePen, type LiveSample } from './live';
import type { Bin } from './pens';

const M = 60_000;
// 5 分と 1 分の格子に揃った基準の時刻。
const T0 = 1000 * 5 * M;
const id = (v: number) => v;

function pen(samples: LiveSample[]): LivePen {
	let p: LivePen = EMPTY_LIVE_PEN;
	for (const s of samples) p = liveAppend(p, s, { retainMs: 120 * M });
	return p;
}
function every(from: number, to: number, stepMs: number, value: (t: number) => number | null) {
	const out: LiveSample[] = [];
	for (let t = from; t < to; t += stepMs) out.push({ tMs: t, value: value(t) });
	return out;
}
function minuteBins(from: number, to: number, value: (t: number) => number | null): Bin[] {
	const out: Bin[] = [];
	for (let t = from; t < to; t += M) {
		const v = value(t);
		out.push({ tMs: t, min: v, max: v });
	}
	return out;
}
/** 線の切れ目の数（`M` の数）。 */
const segments = (s: TrendSeries) =>
	(envelopePath(s.bins, s.binMs, id, id).match(/M/g) ?? []).length;
const tms = (s: TrendSeries) => s.bins.map((b) => b.tMs);
const increasing = (xs: number[]) => xs.every((x, i) => i === 0 || x > xs[i - 1]);

describe('liveBinMs / estimateIntervalMs / liveBins', () => {
	it('区間の幅をサンプル間隔の 1.5 倍以上になるまで整数倍に広げる', () => {
		expect(liveBinMs(1000, 1000)).toBe(2000);
		expect(liveBinMs(M, 1000)).toBe(M);
		expect(liveBinMs(500, 1000)).toBe(1500);
		expect(liveBinMs(1000, undefined)).toBe(1000);
		expect(liveBinMs(NaN, 1000)).toBe(1500);
	});

	it('サンプル間隔は直近の差の中央値', () => {
		expect(estimateIntervalMs([{ tMs: 0, value: 1 }])).toBeUndefined();
		const s = [0, 1000, 2000, 2900, 4000, 9000].map((tMs) => ({ tMs, value: 1 }));
		expect(estimateIntervalMs(s)).toBe(1000);
	});

	it('格子でまとめ、最初の区間は liveFrom で始め、値の無い区間は欠測', () => {
		const s: LiveSample[] = [
			{ tMs: T0 + 30_000, value: 2 },
			{ tMs: T0 + 50_000, value: 4 },
			{ tMs: T0 + M + 10_000, value: null },
			{ tMs: T0 + 2 * M, value: 7 }
		];
		expect(liveBins(s, T0 + 30_000, M)).toEqual([
			{ tMs: T0 + 30_000, min: 2, max: 4 },
			{ tMs: T0 + M, min: null, max: null },
			{ tMs: T0 + 2 * M, min: 7, max: 7 }
		]);
	});

	it('間隔のゆらぎで値の無い格子ができず、線が 1 本のまま', () => {
		// 間隔 1 秒 ± 0.3 秒、履歴の幅 1 秒 → まとめずに点のまま。
		const s: LiveSample[] = [];
		for (let i = 0; i < 300; i++) s.push({ tMs: T0 + i * 1000 + (i % 2 ? 300 : -300), value: i });
		s[0].tMs = T0;
		const p = pen(s);
		const out = hybridData({
			history: null,
			live: { a: p },
			penIds: ['a'],
			binMs: 1000,
			sampleIntervalMs: { a: 1000 }
		})!;
		expect(out.series.a!.bins).toHaveLength(300);
		expect(segments(out.series.a!)).toBe(1);
	});
});

describe('hybridData — 設計書 §8 の受け入れ', () => {
	it('(1) 末尾が未保存: 履歴の最後より新しい値がリングバッファにだけあるとき、その値が描かれる', () => {
		// 履歴は 10 分前〜今。最後の 5 分はまだ保存されておらず欠測。
		const history: TrendData = {
			range: { startMs: T0 - 10 * M, endMs: T0 + 10 * M },
			series: {
				a: {
					bins: minuteBins(T0 - 10 * M, T0 + 10 * M, (t) => (t < T0 + 5 * M ? 1 : null)),
					binMs: M
				}
			}
		};
		const live = { a: pen(every(T0, T0 + 10 * M, 10_000, () => 5)) };
		const out = hybridData({ history, live, penIds: ['a'], binMs: M, nowMs: T0 + 10 * M })!;
		const s = out.series.a!;
		const last = s.bins[s.bins.length - 1];
		expect(last).toEqual({ tMs: T0 + 9 * M, min: 5, max: 5 });
		expect(s.bins.filter((b) => b.tMs >= T0).every((b) => b.min === 5)).toBe(true);
		expect(segments(s)).toBe(1);
		expect(out.range).toEqual({ startMs: T0 - 10 * M, endMs: T0 + 10 * M });
	});

	it('(2) 欠測: 履歴の途中とリングバッファの途中の欠測が、どちらも線を切る', () => {
		const history: TrendData = {
			range: { startMs: T0 - 10 * M, endMs: T0 },
			series: {
				a: { bins: minuteBins(T0 - 10 * M, T0, (t) => (t === T0 - 5 * M ? null : 1)), binMs: M }
			}
		};
		const live = {
			a: pen(every(T0, T0 + 10 * M, 10_000, (t) => (t >= T0 + 3 * M && t < T0 + 4 * M ? null : 2)))
		};
		const out = hybridData({ history, live, penIds: ['a'], binMs: M })!;
		const s = out.series.a!;
		expect(s.bins.find((b) => b.tMs === T0 - 5 * M)).toEqual({
			tMs: T0 - 5 * M,
			min: null,
			max: null
		});
		expect(s.bins.find((b) => b.tMs === T0 + 3 * M)).toEqual({
			tMs: T0 + 3 * M,
			min: null,
			max: null
		});
		// 切れ目 2 つで 3 本（つなぎ目 T0 では切れない）。
		expect(segments(s)).toBe(3);
	});

	it('(3) 重複: liveFrom 以後の時刻が両方にあるとき、線が 1 本だけ描かれる', () => {
		const history: TrendData = {
			range: { startMs: T0 - 5 * M, endMs: T0 + 5 * M },
			series: {
				a: { bins: minuteBins(T0 - 5 * M, T0 + 5 * M, (t) => (t < T0 ? 1 : 999)), binMs: M }
			}
		};
		const live = { a: pen(every(T0, T0 + 5 * M, 10_000, () => 3)) };
		const out = hybridData({ history, live, penIds: ['a'], binMs: M })!;
		const s = out.series.a!;
		expect(s.bins.some((b) => b.max === 999)).toBe(false);
		expect(increasing(tms(s))).toBe(true);
		expect(tms(s)).toEqual(minuteBins(T0 - 5 * M, T0 + 5 * M, () => 0).map((b) => b.tMs));
		expect(segments(s)).toBe(1);
	});

	describe('(4) 境界をまたぐ区間', () => {
		// 履歴は 5 分の区間。liveFrom は 10:03 相当（T0 + 3 分）。
		const history: TrendData = {
			range: { startMs: T0 - 5 * M, endMs: T0 + 10 * M },
			series: {
				a: {
					bins: [
						{ tMs: T0 - 5 * M, min: 1, max: 2 },
						{ tMs: T0, min: 0, max: 100 }, // 10:03 以後の値（100）が混ざっている
						{ tMs: T0 + 5 * M, min: 50, max: 50 }
					],
					binMs: 5 * M
				}
			}
		};
		const liveFrom = T0 + 3 * M;
		const live = {
			a: pen(every(liveFrom, T0 + 10 * M, 1000, (t) => (t === T0 + 4 * M ? 9 : 7)))
		};
		const src = { history, live, penIds: ['a'] };

		it('[区間の始まり, liveFrom) を 1 区間で読む計画を出す', () => {
			expect(boundaryPlan(src)).toEqual([
				{ range: { startMs: T0, endMs: liveFrom }, penIds: ['a'] }
			]);
		});

		it('読み直す前は、その区間を欠測にして履歴の値を数えない', () => {
			const s = hybridData({ ...src, binMs: M })!.series.a!;
			expect(s.bins[1]).toEqual({ tMs: T0, min: null, max: null });
			expect(s.bins.some((b) => b.max === 100 || b.max === 50)).toBe(false);
		});

		it('liveFrom より前は履歴（読み直し）から、後はリングバッファから、どちらも 1 回だけ集計する', () => {
			const [req] = boundaryPlan(src);
			const boundary = boundaryValuesFrom(req, {
				a: { bins: [{ tMs: T0, min: 1, max: 3 }], binMs: 3 * M }
			});
			expect(boundaryPlan(src, boundary)).toEqual([]);
			const s = hybridData({ ...src, binMs: M, boundary })!.series.a!;
			expect(s.binMs).toBe(5 * M);
			expect(s.bins).toEqual([
				{ tMs: T0 - 5 * M, min: 1, max: 2 },
				{ tMs: T0, min: 1, max: 3 },
				{ tMs: liveFrom, min: 7, max: 9 },
				{ tMs: T0 + 5 * M, min: 7, max: 7 }
			]);
			// 両側に値があるので、つなぎ目で線が切れない。
			expect(segments(s)).toBe(1);
		});
	});

	it('(5) 追い出し: 古い値を追い出した後も、追い出した範囲が履歴で欠けずに描かれる', () => {
		const retain = { retainMs: 10 * M };
		let p: LivePen = EMPTY_LIVE_PEN;
		const end = T0 + 11 * M + 10_000;
		for (let t = T0; t <= end; t += 10_000) p = liveAppend(p, { tMs: t, value: 2 }, retain);
		// 11 分を超えたところで 10 分までまとめて追い出した。
		expect(p.liveFrom).toBe(T0 + M + 10_000);

		const history: TrendData = {
			range: { startMs: T0 - 5 * M, endMs: end + 1 },
			series: { a: { bins: minuteBins(T0 - 5 * M, end + 1, () => 1), binMs: M } }
		};
		const src = { history, live: { a: p }, penIds: ['a'] };
		const plan = boundaryPlan(src);
		expect(plan).toEqual([{ range: { startMs: T0 + M, endMs: T0 + M + 10_000 }, penIds: ['a'] }]);
		const boundary = boundaryValuesFrom(plan[0], {
			a: { bins: [{ tMs: T0 + M, min: 1, max: 1 }], binMs: M }
		});
		const s = hybridData({ ...src, binMs: M, boundary })!.series.a!;
		// 追い出した範囲（T0 〜 liveFrom）の区間が履歴で全部ある。
		const evicted = s.bins.filter((b) => b.tMs >= T0 && b.tMs < p.liveFrom!);
		expect(evicted.map((b) => b.tMs)).toEqual([T0, T0 + M]);
		expect(evicted.every((b) => b.min === 1)).toBe(true);
		expect(s.bins.filter((b) => b.tMs >= p.liveFrom!).every((b) => b.min === 2)).toBe(true);
		expect(segments(s)).toBe(1);
	});
});

describe('hybridData — ライブが付いたときの履歴の終わり', () => {
	it('履歴の区間が取得範囲の終わりで切れ、ライブとの隙間（読んでいない時刻）は欠測になる', () => {
		const history: TrendData = {
			range: { startMs: 0, endMs: 500 },
			series: { a: { bins: [{ tMs: 0, min: 1, max: 1 }], binMs: 1000 } }
		};
		const live = { a: pen([1200, 2200].map((tMs) => ({ tMs, value: 5 }))) };
		const out = hybridData({
			history,
			live,
			penIds: ['a'],
			binMs: 1000,
			sampleIntervalMs: { a: 1000 }
		})!;
		const s = out.series.a!;
		expect(s.bins[1]).toEqual({ tMs: 500, min: null, max: null });
		expect(binAt(s.bins, s.binMs, 250)).toEqual({ tMs: 0, min: 1, max: 1 });
		expect(binAt(s.bins, s.binMs, 750)).toBeNull();
		expect(binAt(s.bins, s.binMs, 1300)).not.toBeNull();
		expect(segments(s)).toBe(2);
	});

	it('履歴の途中の穴（行が返っていない隙間）にも欠測の区間が入る', () => {
		const history: TrendData = {
			range: { startMs: 0, endMs: 10_000 },
			series: {
				a: {
					bins: [
						{ tMs: 0, min: 1, max: 1 },
						{ tMs: 3000, min: 2, max: 2 }
					],
					binMs: 1000
				}
			}
		};
		const live = { a: pen([20_000, 21_000, 22_000].map((tMs) => ({ tMs, value: 5 }))) };
		const out = hybridData({
			history,
			live,
			penIds: ['a'],
			binMs: 1000,
			sampleIntervalMs: { a: 1000 }
		})!;
		const s = out.series.a!;
		expect(s.bins.slice(0, 5)).toEqual([
			{ tMs: 0, min: 1, max: 1 },
			{ tMs: 1000, min: null, max: null },
			{ tMs: 3000, min: 2, max: 2 },
			{ tMs: 4000, min: null, max: null },
			expect.objectContaining({ tMs: 20_000 })
		]);
		expect(binAt(s.bins, s.binMs, 1500)).toBeNull();
		expect(binAt(s.bins, s.binMs, 5000)).toBeNull();
		expect(increasing(tms(s))).toBe(true);
	});
});

const S = 1000;
/** 描画とカーソルの両方で、`t` に値が無い（線が `t` を通らず、カーソルが欠測）。 */
function missingAt(s: TrendSeries, t: number) {
	expect(binAt(s.bins, s.binMs, t)).toBeNull();
}
const at = (s: TrendSeries, t: number) => binAt(s.bins, s.binMs, t);

describe('hybridData — 本当の範囲の外は欠測（規則 1 つ）', () => {
	it('withTrueEnds: 本当の終わりが次より前なら欠測を挟み、値の無い区間・終わりが次以後なら挟まない', () => {
		const v = (tMs: number): Bin => ({ tMs, min: 1, max: 1 });
		const gap = (tMs: number): Bin => ({ tMs, min: null, max: null });
		expect(
			withTrueEnds(
				[
					{ bin: v(0), endMs: 10 },
					{ bin: v(10), endMs: 15 },
					{ bin: gap(20), endMs: 25 },
					{ bin: v(30), endMs: 40 }
				],
				50
			)
		).toEqual([v(0), v(10), gap(15), gap(20), v(30), gap(40)]);
		expect(withTrueEnds([{ bin: v(0), endMs: 60 }], 50)).toEqual([v(0)]);
	});

	it('ライブの先頭の途中区間: [liveFrom, 格子の終わり) の外は欠測で、次の値まで線をつながない', () => {
		const live = { a: pen([19 * S, 60 * S].map((tMs) => ({ tMs, value: 1 }))) };
		const out = hybridData({
			history: null,
			live,
			penIds: ['a'],
			binMs: 20 * S,
			sampleIntervalMs: { a: 10 * S }
		})!;
		const s = out.series.a!;
		expect(s.binMs).toBe(20 * S);
		expect(at(s, 19.5 * S)).toEqual({ tMs: 19 * S, min: 1, max: 1 });
		missingAt(s, 30 * S);
		expect(at(s, 60 * S)).not.toBeNull();
		// 19 秒の区間と 60 秒の区間の間（サンプル間隔の 3 倍を超える）で線が切れる。
		expect(segments(s)).toBe(2);
	});

	it('まだライブが無いペン: 他のペンのライブで範囲が延びても、履歴の取得範囲の外は欠測', () => {
		const history: TrendData = {
			range: { startMs: 0, endMs: 15 * S },
			series: {
				a: {
					bins: [
						{ tMs: 0, min: 1, max: 1 },
						{ tMs: 10 * S, min: 2, max: 2 }
					],
					binMs: 10 * S
				}
			}
		};
		const live = {
			a: EMPTY_LIVE_PEN,
			b: pen([20 * S, 30 * S, 40 * S].map((tMs) => ({ tMs, value: 5 })))
		};
		const out = hybridData({
			history,
			live,
			penIds: ['a', 'b'],
			binMs: 10 * S,
			nowMs: 41 * S
		})!;
		expect(out.range.endMs).toBe(41 * S);
		const a = out.series.a!;
		expect(a.binMs).toBe(10 * S);
		expect(at(a, 12 * S)).toEqual({ tMs: 10 * S, min: 2, max: 2 });
		missingAt(a, 17 * S);
		missingAt(a, 30 * S);
		expect(segments(a)).toBe(1);
	});

	it('ライブの無いペンの履歴の途中の穴と、取得範囲の終わり以後に始まる区間は使わない', () => {
		const history: TrendData = {
			range: { startMs: 0, endMs: 30 * S },
			series: {
				a: {
					bins: [
						{ tMs: 0, min: 1, max: 1 },
						{ tMs: 20 * S, min: 2, max: 2 },
						{ tMs: 30 * S, min: 9, max: 9 }
					],
					binMs: 10 * S
				}
			}
		};
		const live = { b: pen([0, 30 * S, 50 * S].map((tMs) => ({ tMs, value: 5 }))) };
		const out = hybridData({ history, live, penIds: ['a', 'b'], binMs: 10 * S })!;
		const a = out.series.a!;
		missingAt(a, 15 * S);
		missingAt(a, 35 * S);
		expect(a.bins.some((b) => b.max === 9)).toBe(false);
		expect(segments(a)).toBe(2);
	});

	it('ライブの途中の空の格子は欠測で、線が切れる', () => {
		const live = { a: pen([0, 10 * S, 60 * S, 70 * S].map((tMs) => ({ tMs, value: 3 }))) };
		const s = hybridData({
			history: null,
			live,
			penIds: ['a'],
			binMs: 20 * S,
			sampleIntervalMs: { a: 10 * S }
		})!.series.a!;
		expect(at(s, 15 * S)).not.toBeNull();
		missingAt(s, 30 * S);
		missingAt(s, 50 * S);
		expect(at(s, 65 * S)).not.toBeNull();
		expect(segments(s)).toBe(2);
	});

	it('ライブの最後の区間は格子の終わりまで。nowMs がその先でも描画は変わらず、その先のカーソルは欠測', () => {
		const live = { a: pen([0, 10 * S, 20 * S].map((tMs) => ({ tMs, value: 3 }))) };
		const base = {
			history: null,
			live,
			penIds: ['a'],
			binMs: 20 * S,
			sampleIntervalMs: { a: 10 * S }
		};
		const near = hybridData({ ...base, nowMs: 30 * S })!;
		const far = hybridData({ ...base, nowMs: 55 * S })!;
		expect(at(near.series.a!, 29 * S)).not.toBeNull();
		expect(at(far.series.a!, 39 * S)).not.toBeNull();
		missingAt(far.series.a!, 45 * S);
		const path = (s: TrendSeries) => envelopePath(s.bins, s.binMs, id, id);
		expect(path(far.series.a!)).toBe(path(near.series.a!));
	});

	it('境界の区間: 読み直した値は liveFrom まで、読み直しがまだなら区間ごと欠測', () => {
		// 履歴は 20 秒の区間。liveFrom = 25 秒、ライブの幅も 20 秒。
		const history: TrendData = {
			range: { startMs: 0, endMs: 60 * S },
			series: {
				a: {
					bins: [
						{ tMs: 0, min: 1, max: 1 },
						{ tMs: 20 * S, min: 1, max: 9 },
						{ tMs: 40 * S, min: 9, max: 9 }
					],
					binMs: 20 * S
				}
			}
		};
		const live = { a: pen([25 * S, 35 * S, 45 * S].map((tMs) => ({ tMs, value: 4 }))) };
		const src = { history, live, penIds: ['a'] };
		const opts = { ...src, binMs: 20 * S, sampleIntervalMs: { a: 10 * S } };
		const before = hybridData(opts)!.series.a!;
		missingAt(before, 22 * S);
		expect(at(before, 30 * S)).not.toBeNull();
		const [req] = boundaryPlan(src);
		const boundary = boundaryValuesFrom(req, {
			a: { bins: [{ tMs: 20 * S, min: 2, max: 2 }], binMs: 5 * S }
		});
		const s = hybridData({ ...opts, boundary })!.series.a!;
		expect(at(s, 22 * S)).toEqual({ tMs: 20 * S, min: 2, max: 2 });
		expect(at(s, 26 * S)).toEqual({ tMs: 25 * S, min: 4, max: 4 });
		// 読み直した区間の終わり = liveFrom = 最初のライブの区間の始まりなので、つながったまま。
		expect(segments(s)).toBe(1);
		expect(s.bins.some((b) => b.max === 9)).toBe(false);
	});

	it('範囲が他のペンで前に広がっても、ライブだけのペンは liveFrom より前が欠測', () => {
		const history: TrendData = {
			range: { startMs: 0, endMs: 20 * S },
			series: {
				a: {
					bins: [
						{ tMs: 0, min: 1, max: 1 },
						{ tMs: 10 * S, min: 1, max: 1 }
					],
					binMs: 10 * S
				}
			}
		};
		const live = { b: pen([30 * S, 40 * S].map((tMs) => ({ tMs, value: 5 }))) };
		const out = hybridData({ history, live, penIds: ['a', 'b'], binMs: 10 * S, nowMs: 45 * S })!;
		expect(out.range).toEqual({ startMs: 0, endMs: 45 * S });
		missingAt(out.series.b!, 5 * S);
		missingAt(out.series.a!, 25 * S);
	});
});

describe('hybridData — そのほか', () => {
	it('履歴が null なら liveFrom からだけ描き、範囲の右端は nowMs', () => {
		const live = { a: pen(every(T0 + 30_000, T0 + 3 * M, 10_000, () => 1)) };
		const out = hybridData({
			history: null,
			live,
			penIds: ['a', 'b'],
			binMs: M,
			nowMs: T0 + 4 * M
		})!;
		expect(out.range).toEqual({ startMs: T0 + 30_000, endMs: T0 + 4 * M });
		expect(out.series.a!.bins[0].tMs).toBe(T0 + 30_000);
		expect(out.series.b).toBeUndefined();
	});

	it('履歴もリングバッファも無ければ null', () => {
		expect(hybridData({ history: null, live: {}, penIds: ['a'], binMs: M })).toBeNull();
		expect(
			hybridData({ history: null, live: { a: EMPTY_LIVE_PEN }, penIds: ['a'], binMs: M })
		).toBeNull();
	});

	it('リングバッファが始まりを待っているペンは履歴のまま', () => {
		const series = { bins: minuteBins(T0, T0 + 3 * M, () => 1), binMs: M };
		const history: TrendData = { range: { startMs: T0, endMs: T0 + 3 * M }, series: { a: series } };
		const out = hybridData({
			history,
			live: { a: EMPTY_LIVE_PEN },
			penIds: ['a'],
			binMs: M,
			nowMs: T0 + 9 * M
		})!;
		expect(out.series.a).toEqual(series);
		expect(out.range).toEqual(history.range);
	});

	it('途切れた後の liveFrom で、それより前は履歴で描く', () => {
		let p = liveBreak(pen(every(T0, T0 + 2 * M, 10_000, () => 5)));
		p = liveAppend(p, { tMs: T0 + 4 * M, value: 6 }, { retainMs: 30 * M });
		const history: TrendData = {
			range: { startMs: T0, endMs: T0 + 5 * M },
			series: { a: { bins: minuteBins(T0, T0 + 5 * M, () => 1), binMs: M } }
		};
		const s = hybridData({ history, live: { a: p }, penIds: ['a'], binMs: M })!.series.a!;
		expect(s.bins).toEqual([
			...minuteBins(T0, T0 + 4 * M, () => 1),
			{ tMs: T0 + 4 * M, min: 6, max: 6 }
		]);
	});

	it('pruneBoundary はいま要るキーだけを残す', () => {
		const history: TrendData = {
			range: { startMs: T0, endMs: T0 + 5 * M },
			series: { a: { bins: [{ tMs: T0, min: 1, max: 1 }], binMs: 5 * M } }
		};
		const src = { history, live: { a: pen([{ tMs: T0 + M, value: 1 }]) }, penIds: ['a'] };
		const keep = boundaryKey('a', T0, T0 + M);
		const old = boundaryKey('a', T0, T0 + 30_000);
		const v = { [keep]: { tMs: T0, min: 1, max: 1 }, [old]: { tMs: T0, min: 2, max: 2 } };
		expect(Object.keys(pruneBoundary(v, src))).toEqual([keep]);
		const kept = pruneBoundary(v, src);
		expect(pruneBoundary(kept, src)).toBe(kept);
	});

	it('同じ範囲のペンは 1 つの要求にまとめる', () => {
		const series = { bins: [{ tMs: T0, min: 1, max: 1 }], binMs: 5 * M };
		const history: TrendData = {
			range: { startMs: T0, endMs: T0 + 5 * M },
			series: { a: series, b: series, c: series }
		};
		const live = {
			a: pen([{ tMs: T0 + M, value: 1 }]),
			b: pen([{ tMs: T0 + M, value: 1 }]),
			c: pen([{ tMs: T0 + 2 * M, value: 1 }])
		};
		expect(boundaryPlan({ history, live, penIds: ['a', 'b', 'c'] })).toEqual([
			{ range: { startMs: T0, endMs: T0 + M }, penIds: ['a', 'b'] },
			{ range: { startMs: T0, endMs: T0 + 2 * M }, penIds: ['c'] }
		]);
	});
});

describe('hybridData — 収集の間隔が周期より少し長い履歴', () => {
	// 実測の収集の間隔（周期 500 ms）。
	const intervals = [515, 500, 499, 501, 500, 500, 500, 485, 515, 485, 516];
	const times = intervals.reduce((ts, d) => [...ts, ts[ts.length - 1] + d], [T0]);
	const point = (tMs: number, v: number | null = 1): Bin => ({ tMs, min: v, max: v });
	const historyOf = (bins: Bin[], endMs: number, startMs = T0): TrendData => ({
		range: { startMs, endMs },
		series: { a: { bins, binMs: 500 } }
	});
	const draw = (history: TrendData, samples?: LiveSample[]) =>
		hybridData({
			history,
			live: samples ? { a: pen(samples) } : {},
			penIds: ['a'],
			binMs: 500,
			sampleIntervalMs: { a: 500 }
		})!.series.a!;
	const gapsAt = (s: TrendSeries) => s.bins.filter((b) => b.min === null).map((b) => b.tMs);
	const end = times[times.length - 1] + 500;

	it('履歴だけ: 線が 1 本のまま', () => {
		const s = draw(
			historyOf(
				times.map((t) => point(t)),
				end
			)
		);
		expect(gapsAt(s)).toEqual([]);
		expect(segments(s)).toBe(1);
	});

	it('ライブあり: 途中もつなぎ目も線が 1 本のまま', () => {
		// liveFrom の直前の間隔は 515 ms。
		const s = draw(
			historyOf(
				times.map((t) => point(t)),
				end
			),
			times.slice(9).map((tMs) => ({ tMs, value: 1 }))
		);
		// 最後の区間の後（ライブの格子の終わり）の欠測は、今までどおり。
		expect(gapsAt(s).filter((t) => t < times[times.length - 1])).toEqual([]);
		expect(segments(s)).toBe(1);
	});

	it('間隔がちょうど 1.5 倍ならつながり、超えたら切れる（1 周期の抜けも）', () => {
		const s = draw(historyOf([point(T0), point(T0 + 750), point(T0 + 1501)], T0 + 2001));
		expect(gapsAt(s)).toEqual([T0 + 1250]);
		expect(segments(s)).toBe(2);
		const skipped = draw(historyOf([point(T0), point(T0 + 1000)], T0 + 1500));
		expect(gapsAt(skipped)).toEqual([T0 + 500]);
		expect(segments(skipped)).toBe(2);
	});

	it('次の区間が欠測なら、間隔が 1.5 倍以内でも延ばさない', () => {
		const s = draw(historyOf([point(T0), point(T0 + 515, null), point(T0 + 1030)], T0 + 1530));
		expect(gapsAt(s)).toEqual([T0 + 500, T0 + 515]);
		expect(segments(s)).toBe(2);
	});

	it("'samples' の系列は延ばさない", () => {
		const history = historyOf([point(T0), point(T0 + 515)], T0 + 1015);
		const s = draw({
			...history,
			series: { a: { ...history.series.a!, kind: 'samples' } }
		});
		expect(gapsAt(s)).toEqual([T0 + 500]);
	});

	it('延長のせいで境界の読み直しが増えない', () => {
		const history = historyOf([point(T0), point(T0 + 515)], T0 + 1015);
		for (const liveFrom of [T0 + 500, T0 + 505]) {
			const live = { a: pen([{ tMs: liveFrom, value: 1 }]) };
			expect(boundaryPlan({ history, live, penIds: ['a'] })).toEqual([]);
		}
	});

	describe('つなぎ目', () => {
		const bins = [point(T0), point(T0 + 515)];

		it('liveFrom まで 1.5 倍以内なら続き', () => {
			const s = draw(historyOf(bins, T0 + 2000), [{ tMs: T0 + 1030, value: 1 }]);
			expect(gapsAt(s)).toEqual([]);
			expect(segments(s)).toBe(1);
		});

		it('liveFrom が遠ければ切れる', () => {
			const s = draw(historyOf(bins, T0 + 2000), [{ tMs: T0 + 1266, value: 1 }]);
			expect(gapsAt(s)).toEqual([T0 + 1015]);
			expect(segments(s)).toBe(2);
		});

		it('履歴の取得範囲の終わりが liveFrom より手前なら切れる', () => {
			const s = draw(historyOf(bins, T0 + 1020), [{ tMs: T0 + 1030, value: 1 }]);
			expect(gapsAt(s)).toEqual([T0 + 1015]);
		});

		it('ライブの最初の区間に値が無ければ延ばさない', () => {
			// liveAppend は null で始まらないので、直接組み立てる。
			const a: LivePen = {
				...pen([{ tMs: T0 + 1030, value: 1 }]),
				samples: [{ tMs: T0 + 1030, value: null }]
			};
			const s = hybridData({
				history: historyOf(bins, T0 + 2000),
				live: { a },
				penIds: ['a'],
				binMs: 500
			})!.series.a!;
			expect(gapsAt(s)).toEqual([T0 + 1015, T0 + 1030]);
		});
	});
});

describe('hybridData — ライブの点（まとめる必要の無い細かさ）', () => {
	// 1 秒間隔（ゆらぎつき）で単調に増える値。
	const jitter = [0, 12, -8, 15, 3, -14, 9, 0];
	const ramp = (from: number, to: number): LiveSample[] => {
		const out: LiveSample[] = [];
		for (let i = from; i < to; i++)
			out.push({ tMs: T0 + i * S + jitter[i % jitter.length], value: i * 10 });
		return out;
	};
	const asBins = (samples: LiveSample[]): Bin[] =>
		samples.map((s) => ({ tMs: s.tMs, min: s.value, max: s.value }));
	const draw = (samples: LiveSample[], extra: Partial<Parameters<typeof hybridData>[0]> = {}) =>
		hybridData({
			history: null,
			live: { a: pen(samples) },
			penIds: ['a'],
			binMs: 100,
			sampleIntervalMs: { a: S },
			nowMs: samples[samples.length - 1].tMs + S,
			...extra
		})!.series.a!;
	const path = (s: TrendSeries, endMs: number) =>
		envelopePath(s.bins, s.binMs, id, id, { startMs: T0, endMs });
	const points = (d: string) =>
		d
			.split(/[ML]/)
			.slice(1)
			.map((p) => p.split(',').map(Number));

	it('単調な値で段（水平・垂直の線）ができず、履歴から描いた線と同じ', () => {
		const samples = ramp(0, 30);
		const end = samples[29].tMs + S;
		const d = path(draw(samples), end);
		const pts = points(d);
		expect(pts).toHaveLength(30);
		for (let i = 1; i < pts.length; i++) {
			expect(pts[i][0]).toBeGreaterThan(pts[i - 1][0]);
			expect(pts[i][1]).toBeGreaterThan(pts[i - 1][1]);
		}
		// 途中まで履歴・その後ライブでも、全部が履歴でも、線は同じ。
		const historyOf = (n: number): TrendData => ({
			range: { startMs: T0, endMs: n < 30 ? samples[n].tMs : end },
			series: { a: { bins: asBins(samples.slice(0, n)), binMs: S } }
		});
		const all = hybridData({ history: historyOf(30), live: {}, penIds: ['a'], binMs: 100 })!;
		// 履歴だけの系列は区間を収集周期の幅で切るので、ゆらぎの半分（15 ms）までの差は残る。
		const whole = points(path(all.series.a!, end));
		expect(whole.map((p) => p[1])).toEqual(pts.map((p) => p[1]));
		whole.forEach((p, i) => expect(Math.abs(p[0] - pts[i][0])).toBeLessThan(15));
		expect(path(draw(samples.slice(10), { history: historyOf(10) }), end)).toBe(d);
	});

	it('null のサンプルで切れる', () => {
		const samples = ramp(0, 10);
		samples[5].value = null;
		const s = draw(samples);
		expect(segments(s)).toBe(2);
		missingAt(s, samples[5].tMs + 10);
		expect(at(s, samples[4].tMs + 10)).toMatchObject({ min: 40, max: 40 });
		expect(at(s, samples[6].tMs + 10)).toMatchObject({ min: 60, max: 60 });
	});

	it('欠測の始まりの印（liveObserve）で、線・カーソル・bit の帯が切れる', () => {
		const samples: LiveSample[] = [
			{ tMs: T0, value: 1 },
			{ tMs: T0 + S, value: null, mark: true },
			{ tMs: T0 + 10 * S, value: 1 }
		];
		const range = { startMs: T0, endMs: T0 + 5 * S };
		for (const n of [2, 3]) {
			const s = draw(samples.slice(0, n), {
				sampleIntervalMs: { a: 5 * S },
				nowMs: T0 + (n === 2 ? 5 : 11) * S
			});
			expect(segments(s)).toBe(n - 1);
			expect(at(s, T0 + S - 1)).toMatchObject({ min: 1 });
			missingAt(s, T0 + S);
			missingAt(s, T0 + 5 * S - 1);
			expect(bitSpans(s.bins, s.binMs, id, range)).toEqual([{ x: T0, width: S, state: 'true' }]);
		}
	});

	describe('格子にまとめるときの末尾の欠測', () => {
		const w = 10 * S;
		const grid = (samples: LiveSample[], nowMs: number) => draw(samples, { binMs: w, nowMs });
		const value = (d: number): LiveSample => ({ tMs: T0 + d, value: 1 });
		const none = (d: number, mark?: true): LiveSample => ({ tMs: T0 + d, value: null, mark });
		const bands = (s: TrendSeries, endMs: number) =>
			bitSpans(s.bins, s.binMs, id, { startMs: T0, endMs });

		it('最後の格子は、末尾に続く null の最初の時刻で値・カーソル・帯が切れる', () => {
			// 欠測の始まりの印と、印でない bad の null が続く場合。
			for (const tail of [[none(S, true)], [none(S), none(2 * S)]]) {
				const s = grid([value(0), ...tail], T0 + 5 * S);
				expect(s.binMs).toBe(w);
				expect(s.bins).toEqual([
					{ tMs: T0, min: 1, max: 1 },
					{ tMs: T0 + S, min: null, max: null }
				]);
				expect(at(s, T0 + S - 1)).toMatchObject({ min: 1 });
				missingAt(s, T0 + S);
				missingAt(s, T0 + 5 * S - 1);
				expect(bands(s, T0 + 5 * S)).toEqual([{ x: T0, width: S, state: 'true' }]);
			}
		});

		it('次の観測が同じ格子に来たら、格子の終わりまで戻る', () => {
			const s = grid([value(0), none(S, true), value(6 * S)], T0 + 7 * S);
			expect(s.bins).toEqual([{ tMs: T0, min: 1, max: 1 }]);
			expect(at(s, T0 + S)).not.toBeNull();
			expect(at(s, T0 + w - 1)).not.toBeNull();
		});

		it('途中の格子の欠測は集約に表れない', () => {
			const s = grid([value(0), none(S, true), value(12 * S)], T0 + 13 * S);
			expect(at(s, T0 + w - 1)).toMatchObject({ min: 1, max: 1 });
		});

		it('値が続く末尾は、格子の終わりまで', () => {
			const s = grid([value(0), value(S)], T0 + 5 * S);
			expect(s.bins).toEqual([{ tMs: T0, min: 1, max: 1 }]);
			expect(bands(s, T0 + w)).toEqual([{ x: T0, width: w, state: 'true' }]);
		});
	});

	it('間隔が LIVE_GAP_RATIO 倍までつながり、超えたら 1 間隔分で切れる', () => {
		const limit = LIVE_GAP_RATIO * S;
		const two = (gap: number) => draw([T0, T0 + gap].map((tMs) => ({ tMs, value: 1 })));
		expect(segments(two(limit))).toBe(1);
		expect(at(two(limit), T0 + limit - 1)).not.toBeNull();
		const cut = two(limit + 1);
		expect(segments(cut)).toBe(2);
		expect(at(cut, T0 + S - 1)).not.toBeNull();
		missingAt(cut, T0 + S);
	});

	it('最後のサンプルは、次を待つ間だけ今まで伸び、届かなければ 1 間隔分に戻る', () => {
		const samples = ramp(0, 5);
		const last = samples[4].tMs;
		expect(at(draw(samples, { nowMs: last + 2500 }), last + 2400)).not.toBeNull();
		const stale = draw(samples, { nowMs: last + 10 * S });
		expect(at(stale, last + S - 1)).not.toBeNull();
		missingAt(stale, last + S);
	});

	it('収集周期の長いタグ（10 秒）も観測ごとの点になる', () => {
		const samples = [0, 1, 2, 3].map((i) => ({ tMs: T0 + i * 10 * S, value: i }));
		const s = draw(samples, { sampleIntervalMs: { a: 10 * S }, nowMs: T0 + 35 * S });
		expect(s.bins).toEqual(asBins(samples));
		expect(segments(s)).toBe(1);
	});

	it('広い時間窓（基の幅がサンプル間隔の 1.5 倍以上）では格子にまとめる', () => {
		const s = draw(ramp(0, 30), { binMs: 5 * S });
		expect(s.binMs).toBe(5 * S);
		expect(s.bins.length).toBeLessThanOrEqual(7);
		expect(s.bins[1]).toEqual({ tMs: T0 + 5 * S, min: 60, max: 100 });
	});

	it('格子でも、サンプルが 1 つ飛んで空の格子ができただけなら切れない', () => {
		// 幅 1.5 秒の格子で、[1.5, 3) 秒が空（間隔 2 秒）。
		const samples = [0, 1400, 3400, 4400].map((d) => ({ tMs: T0 + d, value: 1 }));
		const s = draw(samples, { binMs: 1500 });
		expect(segments(s)).toBe(1);
		expect(at(s, T0 + 2 * S)).not.toBeNull();
	});

	it('bit の帯: 履歴・つなぎ目・ライブを通して記録なしが無く、値の変わり目はサンプルの時刻', () => {
		const samples = ramp(0, 20).map((s, i) => ({ ...s, value: i >= 12 ? 1 : 0 }));
		const end = samples[19].tMs + S;
		const history: TrendData = {
			range: { startMs: T0, endMs: samples[8].tMs },
			series: { a: { bins: asBins(samples.slice(0, 8)), binMs: S } }
		};
		const s = draw(samples.slice(8), { history });
		const range = { startMs: T0, endMs: end };
		expect(bitMissingSpans(s.bins, s.binMs, id, range)).toEqual([]);
		expect(bitSpans(s.bins, s.binMs, id, range)).toEqual([
			{ x: samples[12].tMs, width: end - samples[12].tMs, state: 'true' }
		]);
	});
});

describe('createBoundaryLoader', () => {
	beforeEach(() => vi.useFakeTimers());
	afterEach(() => vi.useRealTimers());

	const req = (end: number, penIds = ['a']): BoundaryRequest => ({
		range: { startMs: 0, endMs: end },
		penIds
	});

	it('debounce の後に区間 1 つで読み、同じ計画を何度渡しても読み直さない', async () => {
		const fetch = vi.fn(async (_req: TrendFetchRequest) => ({
			a: { bins: [{ tMs: 0, min: 1, max: 2 }], binMs: 10 }
		}));
		const onResult = vi.fn();
		const loader = createBoundaryLoader({ fetch, onResult });
		loader.request([req(10)]);
		loader.request([req(10)]);
		await vi.advanceTimersByTimeAsync(199);
		expect(fetch).not.toHaveBeenCalled();
		loader.request([req(10)]);
		await vi.advanceTimersByTimeAsync(1);
		expect(fetch).toHaveBeenCalledTimes(1);
		expect(fetch.mock.calls[0][0]).toMatchObject({ range: { startMs: 0, endMs: 10 }, bins: 1 });
		await vi.runAllTimersAsync();
		expect(onResult).toHaveBeenCalledWith(
			{ [boundaryKey('a', 0, 10)]: { tMs: 0, min: 1, max: 2 } },
			req(10)
		);
	});

	it('計画から消えた要求は abort し、遅れて返っても渡さない', async () => {
		let resolve!: (v: Record<string, TrendSeries>) => void;
		const signals: AbortSignal[] = [];
		const fetch = vi.fn(({ signal }: { signal: AbortSignal }) => {
			signals.push(signal);
			return new Promise<Record<string, TrendSeries>>((r) => (resolve = r));
		});
		const onResult = vi.fn();
		const loader = createBoundaryLoader({ fetch, onResult });
		loader.request([req(10)]);
		await vi.advanceTimersByTimeAsync(200);
		loader.request([req(20)]);
		expect(signals[0].aborted).toBe(true);
		resolve({ a: { bins: [], binMs: 10 } });
		await vi.advanceTimersByTimeAsync(0);
		expect(onResult).not.toHaveBeenCalled();
		await vi.advanceTimersByTimeAsync(200);
		expect(fetch).toHaveBeenCalledTimes(2);
		loader.dispose();
		expect(signals[1].aborted).toBe(true);
	});

	it('失敗した要求は onError に渡し、計画から消えるまで読み直さない', async () => {
		const fetch = vi.fn(async () => {
			throw new Error('boom');
		});
		const onError = vi.fn();
		const loader = createBoundaryLoader({ fetch, onResult: vi.fn(), onError });
		loader.request([req(10)]);
		await vi.runAllTimersAsync();
		expect(onError).toHaveBeenCalledTimes(1);
		loader.request([req(10)]);
		await vi.runAllTimersAsync();
		expect(fetch).toHaveBeenCalledTimes(1);
		loader.request([]);
		loader.request([req(10)]);
		await vi.runAllTimersAsync();
		expect(fetch).toHaveBeenCalledTimes(2);
	});
});
