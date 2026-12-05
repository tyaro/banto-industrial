import { describe, expect, it } from 'vitest';
import { pickTimeStep, timeGrid, timeTicks, TIME_TICK_STEPS_MS } from './timeTicks';

// vitest.config.ts で TZ=Asia/Tokyo（UTC+9、夏時間なし）に固定している。
const jst = (y: number, mo: number, d: number, h = 0, mi = 0, s = 0) =>
	Date.UTC(y, mo - 1, d, h - 9, mi, s);
const MIN = 60_000;
const H = 60 * MIN;
const DAY = 24 * H;

describe('timeTicks', () => {
	it('時間帯が Asia/Tokyo に固定されている', () => {
		expect(new Date(jst(2026, 11, 20)).getHours()).toBe(0);
	});

	it('1 時間を 800px なら 10 分刻みで、ローカルの区切りに揃える', () => {
		const ticks = timeTicks(
			{ startMs: jst(2026, 11, 20, 9, 3), endMs: jst(2026, 11, 20, 10, 3) },
			800
		);
		expect(ticks.map((t) => t.label)).toEqual([
			'09:10',
			'09:20',
			'09:30',
			'09:40',
			'09:50',
			'10:00'
		]);
		expect(ticks[0].tMs).toBe(jst(2026, 11, 20, 9, 10));
	});

	it('ラベルが minLabelPx 以上離れる最小の刻みを選ぶ', () => {
		expect(pickTimeStep(H, 800, 80)).toBe(10 * MIN); // 10 分 = 133px
		expect(pickTimeStep(H, 800, 140)).toBe(15 * MIN);
		expect(pickTimeStep(60_000, 800, 80)).toBe(10_000);
		// どれも足りなければ 7 日
		expect(pickTimeStep(365 * DAY, 100, 80)).toBe(7 * DAY);
	});

	it('1 分未満の刻みは秒まで出す', () => {
		const ticks = timeTicks(
			{ startMs: jst(2026, 11, 20, 9, 0, 0), endMs: jst(2026, 11, 20, 9, 1, 0) },
			800
		);
		expect(ticks[0].label).toBe('09:00:00');
		expect(ticks[1].label).toBe('09:00:10');
	});

	it('日をまたぐ範囲では日付を付ける', () => {
		const ticks = timeTicks({ startMs: jst(2026, 11, 20, 20), endMs: jst(2026, 11, 21, 4) }, 400);
		expect(ticks.map((t) => t.label)).toEqual([
			'11/20 20:00',
			'11/20 22:00',
			'11/21 00:00',
			'11/21 02:00',
			'11/21 04:00'
		]);
	});

	it('日刻みはローカルの 0 時に揃え、M/D で出す', () => {
		const ticks = timeTicks({ startMs: jst(2026, 11, 1, 5), endMs: jst(2026, 11, 8, 5) }, 700);
		expect(ticks.map((t) => t.label)).toEqual([
			'11/2',
			'11/3',
			'11/4',
			'11/5',
			'11/6',
			'11/7',
			'11/8'
		]);
		expect(ticks[0].tMs).toBe(jst(2026, 11, 2));
	});

	it('7 日刻みは月曜の 0 時に揃える', () => {
		// 2026-11-02 は月曜
		const ticks = timeTicks({ startMs: jst(2026, 10, 31), endMs: jst(2026, 11, 30) }, 300);
		expect(ticks.map((t) => t.label)).toEqual(['11/2', '11/9', '11/16', '11/23', '11/30']);
		for (const t of ticks) expect(new Date(t.tMs).getDay()).toBe(1);
	});

	it('不正な入力では空', () => {
		expect(timeTicks({ startMs: 1, endMs: 0 }, 800)).toEqual([]);
		expect(timeTicks({ startMs: 0, endMs: H }, 0)).toEqual([]);
		expect(timeTicks({ startMs: 0, endMs: H }, NaN)).toEqual([]);
	});

	it('目盛りは範囲の中で昇順', () => {
		const r = { startMs: jst(2026, 11, 20, 1, 7), endMs: jst(2026, 11, 21, 9, 13) };
		const ticks = timeTicks(r, 1200);
		expect(ticks.length).toBeGreaterThan(2);
		for (let i = 0; i < ticks.length; i++) {
			expect(ticks[i].tMs).toBeGreaterThanOrEqual(r.startMs);
			expect(ticks[i].tMs).toBeLessThanOrEqual(r.endMs);
			if (i > 0) expect(ticks[i].tMs).toBeGreaterThan(ticks[i - 1].tMs);
		}
	});
});

describe('timeGrid', () => {
	const hour = { startMs: jst(2026, 11, 20, 9, 3), endMs: jst(2026, 11, 20, 10, 3) };
	const ranges = [
		hour,
		{ startMs: jst(2026, 11, 20, 20), endMs: jst(2026, 11, 21, 4) },
		{ startMs: jst(2026, 11, 1, 5), endMs: jst(2026, 11, 8, 5) },
		{ startMs: jst(2026, 10, 31), endMs: jst(2026, 11, 30) }
	];

	it('自動（未指定・null）は timeTicks と同じ', () => {
		for (const r of ranges) {
			for (const opts of [undefined, {}, { stepMs: null }, { stepMs: undefined }]) {
				const g = timeGrid(r, 800, opts);
				const ticks = timeTicks(r, 800);
				expect(g.ticks).toEqual(ticks);
				expect(g.lines).toEqual(ticks.map((t) => t.tMs));
				expect(g.fallback).toBeNull();
				expect(g.requestedStepMs).toBeNull();
				expect(g.stepMs).toBe(pickTimeStep(r.endMs - r.startMs, 800));
				expect(g.labelStepMs).toBe(g.stepMs);
			}
		}
	});

	it('範囲が不正・幅が正でないなら空', () => {
		const g = timeGrid({ startMs: 1, endMs: 0 }, 800, { stepMs: MIN });
		expect(g).toEqual({
			lines: [],
			ticks: [],
			stepMs: 0,
			labelStepMs: 0,
			requestedStepMs: MIN,
			fallback: null
		});
		expect(timeGrid(hour, 0).lines).toEqual([]);
		expect(timeGrid(hour, NaN).ticks).toEqual([]);
	});

	it('1 分: 1 時間・800px で罫線 61 本（両端を含む）、ラベルは 10 分に間引く', () => {
		const g = timeGrid(hour, 800, { stepMs: MIN });
		expect(g.fallback).toBeNull();
		expect(g.stepMs).toBe(MIN);
		expect(g.lines).toHaveLength(61);
		expect(g.lines[0]).toBe(jst(2026, 11, 20, 9, 3));
		expect(g.lines[60]).toBe(jst(2026, 11, 20, 10, 3));
		expect(g.labelStepMs).toBe(10 * MIN);
		expect(g.ticks.map((t) => t.label)).toEqual([
			'09:10',
			'09:20',
			'09:30',
			'09:40',
			'09:50',
			'10:00'
		]);
	});

	it('5 分: 罫線は 5 分の区切り、ラベルは 10 分', () => {
		const g = timeGrid(hour, 800, { stepMs: 5 * MIN });
		expect(g.lines).toHaveLength(12);
		expect(g.lines[0]).toBe(jst(2026, 11, 20, 9, 5));
		expect(g.lines[11]).toBe(jst(2026, 11, 20, 10, 0));
		expect(g.labelStepMs).toBe(10 * MIN);
		expect(g.ticks).toHaveLength(6);
	});

	it('10 分: ラベルも 10 分のまま', () => {
		const g = timeGrid(hour, 800, { stepMs: 10 * MIN });
		expect(g.lines).toHaveLength(6);
		expect(g.lines[0]).toBe(jst(2026, 11, 20, 9, 10));
		expect(g.labelStepMs).toBe(g.stepMs);
		expect(g.ticks.map((t) => t.tMs)).toEqual(g.lines);
	});

	it('間引きは刻みの倍数だけ（10 分刻みで 15 分は使わず 30 分）', () => {
		// 3 時間・800px: 15 分 = 66px < 80、30 分 = 133px。10 分刻みなら 30 分。
		const r = { startMs: jst(2026, 11, 20, 9), endMs: jst(2026, 11, 20, 12) };
		const g = timeGrid(r, 800, { stepMs: 10 * MIN, minLabelPx: 60 });
		// 15 分 = 66px >= 60 だが 10 分の倍数ではない。10 分 = 44px < 60、30 分 = 133px。
		expect(g.labelStepMs).toBe(30 * MIN);
	});

	it('ticks は lines の部分集合', () => {
		for (const r of ranges) {
			for (const step of TIME_TICK_STEPS_MS) {
				const g = timeGrid(r, 800, { stepMs: step });
				const set = new Set(g.lines);
				for (const t of g.ticks) expect(set.has(t.tMs)).toBe(true);
			}
		}
	});

	it('細かすぎる指定は too-dense で自動と同じ', () => {
		const day = { startMs: jst(2026, 11, 20), endMs: jst(2026, 11, 21) };
		const g = timeGrid(day, 800, { stepMs: MIN });
		expect(g.fallback).toBe('too-dense');
		expect(g.requestedStepMs).toBe(MIN);
		const auto = timeGrid(day, 800);
		expect(g.lines).toEqual(auto.lines);
		expect(g.ticks).toEqual(auto.ticks);
		expect(g.stepMs).toBe(auto.stepMs);
	});

	it('間隔は足りても本数が上限を超えるなら too-dense', () => {
		const r = { startMs: jst(2026, 11, 20, 9), endMs: jst(2026, 11, 20, 9, 10) };
		const g = timeGrid(r, 4000, { stepMs: 1000 });
		expect(g.fallback).toBe('too-dense');
		expect(g.stepMs).toBe(pickTimeStep(10 * MIN, 4000));
	});

	it('ちょうど 500 本なら使える（1 分刻み・08:19 まで）、501 本なら too-dense', () => {
		const ok = timeGrid(
			{ startMs: jst(2026, 11, 20, 0, 0), endMs: jst(2026, 11, 20, 8, 19) },
			3000,
			{
				stepMs: MIN
			}
		);
		expect(ok.fallback).toBeNull();
		expect(ok.lines.length).toBe(500);
		const over = timeGrid(
			{ startMs: jst(2026, 11, 20, 0, 0), endMs: jst(2026, 11, 20, 8, 20) },
			3000,
			{
				stepMs: MIN
			}
		);
		expect(over.fallback).toBe('too-dense');
	});

	it('候補に無い刻みは unsupported-step で自動と同じ', () => {
		for (const bad of [7 * MIN, 0, -60_000, NaN, Infinity]) {
			const g = timeGrid(hour, 800, { stepMs: bad });
			expect(g.fallback).toBe('unsupported-step');
			expect(g.ticks).toEqual(timeTicks(hour, 800));
			expect(g.lines).toEqual(g.ticks.map((t) => t.tMs));
		}
	});

	it('1 日: 10 日で罫線は 0 時、ラベルは M/D', () => {
		const r = { startMs: jst(2026, 11, 20, 5), endMs: jst(2026, 11, 30, 5) };
		const g = timeGrid(r, 800, { stepMs: DAY });
		expect(g.fallback).toBeNull();
		expect(g.lines).toHaveLength(10);
		expect(g.lines[0]).toBe(jst(2026, 11, 21));
		expect(g.ticks[0].label).toBe('11/21');
		expect(g.labelStepMs).toBe(DAY);
	});
});
