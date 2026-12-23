import { describe, expect, it } from 'vitest';
import type { ComputedItem, ReportCell, ReportNote } from '#lib/banto/reportsAdmin.js';
import {
	DAILY_VIEW_FAILED_MESSAGE,
	PARTIAL_MARK,
	cellView,
	classifyDailyError,
	dailyViewQuery,
	formatOnTime,
	formatValue,
	noteText,
	parseDate,
	parseReportId,
	resolveDailyDate,
	resolveDecimals,
	rowLabels,
	shiftDay,
	tailCellView,
	todayLocal
} from './reportDailyView';

function item(over: Partial<ComputedItem> = {}): ComputedItem {
	return {
		tagId: 1,
		heading: '流量',
		aggregation: 'average',
		unit: 'm3',
		decimals: 1,
		cells: [],
		tail: { max: null, min: null, avg: null, sum: null },
		...over
	};
}
const pad2 = (n: number) => String(n).padStart(2, '0');
const cell = (over: Partial<ReportCell>): ReportCell => ({
	value: 1.234,
	state: 'ok',
	validMs: 0,
	...over
});

describe('値の整形', () => {
	it('桁の既定と丸め', () => {
		expect(resolveDecimals(null)).toBe(2);
		expect(resolveDecimals(9)).toBe(6);
		expect(resolveDecimals(-1)).toBe(0);
		expect(formatValue(1.2345, item({ decimals: 2 }))).toBe('1.23');
		expect(formatValue(5, item({ decimals: null }))).toBe('5.00');
	});
	it('非有限は空', () => {
		expect(formatValue(null, item())).toBe('');
		expect(formatValue(NaN, item())).toBe('');
		expect(formatValue(Infinity, item())).toBe('');
	});
	it('on_time は h:mm（24 時間超え可、負・NaN は空）', () => {
		expect(formatOnTime(0)).toBe('0:00');
		expect(formatOnTime(90 * 60_000)).toBe('1:30');
		expect(formatOnTime(25 * 3_600_000)).toBe('25:00');
		expect(formatOnTime(-1)).toBe('');
		expect(formatOnTime(NaN)).toBe('');
		expect(formatValue(3_600_000, item({ aggregation: 'on_time' }))).toBe('1:00');
	});
});

describe('欄の表示', () => {
	it('状態ごとの文字と印', () => {
		expect(cellView(cell({}), item())).toMatchObject({ text: '1.2', mark: '', muted: false });
		expect(cellView(cell({ state: 'partial' }), item())).toMatchObject({
			text: '1.2',
			mark: PARTIAL_MARK
		});
		expect(cellView(cell({ state: 'noRecord', value: null }), item())).toMatchObject({
			text: '',
			mark: '記録なし',
			muted: true
		});
		expect(cellView(cell({ state: 'pending', value: null }), item()).mark).toBe('まだ');
		expect(cellView(cell({ state: 'notApplicable', value: null }), item()).mark).toBe(
			'当てられない'
		);
	});
	it('末尾の欄', () => {
		expect(tailCellView(null, item()).text).toBe('−');
		expect(tailCellView({ value: null, outOfRange: true, incomplete: false }, item()).mark).toBe(
			'計算の範囲外'
		);
		expect(tailCellView({ value: null, outOfRange: false, incomplete: false }, item()).text).toBe(
			'−'
		);
		expect(tailCellView({ value: 2, outOfRange: false, incomplete: true }, item())).toMatchObject({
			text: '2.0',
			mark: PARTIAL_MARK
		});
	});
	it('行見出しと注記', () => {
		const hours = (hs: number[]) => hs.map((localHour) => ({ localHour }));
		const seq24 = Array.from({ length: 24 }, (_, i) => i);
		const l24 = rowLabels(hours(seq24));
		expect(l24).toHaveLength(24);
		expect(l24[0]).toBe('0 時');
		expect(l24[23]).toBe('23 時');
		const l25 = rowLabels(hours([0, 1, 1, 2, ...seq24.slice(3)]));
		expect(l25).toHaveLength(25);
		expect(l25.slice(0, 4)).toEqual(['0 時', '1 時（1 回目）', '1 時（2 回目）', '2 時']);
		const l23 = rowLabels(hours([0, 1, ...seq24.slice(3)]));
		expect(l23).toHaveLength(23);
		expect(l23.slice(0, 3)).toEqual(['0 時', '1 時', '3 時']);
		const note = {
			page: 0,
			item: 0,
			kind: 'partial',
			row: 1,
			percent: 80,
			storedUnits: [],
			message: 'x'
		} satisfies ReportNote;
		expect(noteText(note, [{ heading: '1 号機', items: [] }])).toBe('〔1 号機〕x');
		expect(noteText(note, [{ heading: null, items: [] }])).toBe('x');
	});

	it('行見出しの時刻と翌日', () => {
		const daily = (...rows: [number, string, boolean?][]) =>
			rowLabels(
				rows.map(([localHour, localTime, next]) => ({
					localHour,
					localTime,
					localDate: next ? '2026-11-02' : '2026-11-01'
				}))
			);
		const seq24 = Array.from({ length: 24 }, (_, i) => i);
		// 固定 +5:30 の 0 時始まり。
		expect(daily(...seq24.map((h): [number, string] => [h, `${pad2(h)}:00`]))).toEqual(
			seq24.map((h) => `${h} 時`)
		);
		expect(daily([23, '23:00'], [0, '00:00', true])).toEqual(['23 時', '翌 0 時']);
		// 30 分の夏時間の開始日と終了日。
		expect(daily([0, '00:00'], [1, '01:00'], [2, '02:30'])).toEqual(['00:00', '01:00', '02:30']);
		expect(daily([0, '00:00'], [1, '01:00'], [1, '01:30'])).toEqual(['00:00', '01:00', '01:30']);
		// 08:30 始まり。08:30 と翌 08:30 は別の見出し。
		expect(daily([8, '08:30'], [0, '00:30', true], [8, '08:30', true])).toEqual([
			'08:30',
			'翌 00:30',
			'翌 08:30'
		]);
		expect(daily([1, '01:30'], [1, '01:30'], [2, '02:30'])).toEqual([
			'01:30（1 回目）',
			'01:30（2 回目）',
			'02:30'
		]);
	});
});

describe('日付', () => {
	it('実在判定', () => {
		expect(parseDate('2028-02-29')).toEqual({ y: 2028, m: 2, d: 29 });
		expect(parseDate('2027-02-29')).toBeNull();
		expect(parseDate('2026-13-01')).toBeNull();
		expect(parseDate('2026-1-1')).toBeNull();
		expect(parseDate(null)).toBeNull();
	});
	it('前日・翌日（月末・年末・うるう年）', () => {
		expect(shiftDay('2026-12-31', 1)).toBe('2027-01-01');
		expect(shiftDay('2027-01-01', -1)).toBe('2026-12-31');
		expect(shiftDay('2028-02-28', 1)).toBe('2028-02-29');
		expect(shiftDay('2028-02-29', 1)).toBe('2028-03-01');
		expect(shiftDay('2027-02-28', 1)).toBe('2027-03-01');
		expect(shiftDay('2026-03-01', -1)).toBe('2026-02-28');
		expect(shiftDay('bad', 1)).toBeNull();
	});
	it('今日は端末のローカル、省略だけが今日で不正な日付は不正', () => {
		const now = new Date(2026, 11, 8, 0, 30).getTime();
		expect(todayLocal(now)).toBe('2026-12-08');
		expect(resolveDailyDate(null, now)).toEqual({ ok: true, date: '2026-12-08' });
		expect(resolveDailyDate('2026-11-01', now)).toEqual({ ok: true, date: '2026-11-01' });
		for (const bad of ['', '2026-02-30', '2026-13-01', 'abc']) {
			expect(resolveDailyDate(bad, now)).toEqual({ ok: false, raw: bad });
		}
	});
});

describe('query・誤り', () => {
	it('id の解釈', () => {
		expect(parseReportId('12')).toBe(12);
		expect(parseReportId(null)).toBeNull();
		expect(parseReportId('0')).toBeNull();
		expect(parseReportId('1.5')).toBeNull();
		expect(parseReportId('abc')).toBeNull();
		expect(parseReportId('-3')).toBeNull();
		expect(dailyViewQuery(3, '2026-12-08')).toBe('?id=3&date=2026-12-08');
	});
	it('誤りの分類', () => {
		expect(classifyDailyError({ body: { kind: 'not_found', message: 'x' } })).toEqual({
			kind: 'notFound'
		});
		expect(
			classifyDailyError({
				body: { kind: 'validation', field_errors: [{ field: 'date', message: '読めません' }] }
			})
		).toEqual({ kind: 'invalid', message: '読めません' });
		expect(classifyDailyError(new Error('boom'))).toEqual({
			kind: 'failed',
			message: DAILY_VIEW_FAILED_MESSAGE
		});
		expect(classifyDailyError({ body: { kind: 'storage', message: 'secret' } }).kind).toBe(
			'failed'
		);
	});
});
