import { describe, expect, it } from 'vitest';
import type { ComputedItem, ReportCell, ReportNote } from '#lib/banto/reportsAdmin.js';
import {
	DAILY_VIEW_FAILED_MESSAGE,
	PARTIAL_MARK,
	cellView,
	classifyDailyError,
	dailyViewQuery,
	formatDecimal,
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

// 期待値は Excel の COM の `.Text` で読んだ値（完成版の xlsx と同じ書式。2026-12-23 に確かめた）。
describe('Excel の表示と同じ丸め', () => {
	it.each<[number, number, string]>([
		[53.4625, 3, '53.463'],
		[-53.4625, 3, '-53.463'],
		[1.005, 2, '1.01'],
		[-1.005, 2, '-1.01'],
		[2.675, 2, '2.68'],
		[-2.675, 2, '-2.68'],
		[0.125, 2, '0.13'],
		[1.45, 1, '1.5'],
		[0.5, 0, '1'],
		[2.5, 0, '3'],
		[-0.5, 0, '-1'],
		[-2.5, 0, '-3'],
		[10 / 3, 2, '3.33'],
		[115.55 / 3, 3, '38.517'],
		[1283.5 / 24, 3, '53.479'],
		[2 / 3, 6, '0.666667'],
		[1.00499999999999, 2, '1.00'],
		[9.995, 2, '10.00'],
		[99.9995, 3, '100.000'],
		[999999.5, 0, '1000000'],
		[0, 0, '0'],
		[0, 2, '0.00'],
		[-0, 2, '0.00'],
		[-0.001, 2, '0.00'],
		[-0.005, 2, '-0.01'],
		[-0.4, 0, '0'],
		[-1e-7, 6, '0.000000'],
		[5e-7, 6, '0.000001'],
		[-1e-10, 2, '0.00'],
		[5e-324, 6, '0.000000'],
		// 有効 15 桁より下は 0。指数の表記にはしない。
		[123456789012.3456, 6, '123456789012.346000'],
		[1.2345678901234568e17, 2, '123456789012346000.00'],
		[1e21, 2, '1000000000000000000000.00'],
		[-1.5e22, 1, '-15000000000000000000000.0'],
		// 2 進の値が 15 桁の間のちょうど半分なら、15 桁にするところは切り捨てる。
		[25084231511672.75, 4, '25084231511672.7000'],
		[-376181973756425.5, 2, '-376181973756425.00']
	])('小数 %s（%s 桁）→ %s', (value, decimals, text) => {
		expect(formatDecimal(value, decimals)).toBe(text);
	});

	it.each<[number, string]>([
		[59_999, '0:01'],
		[1_343_999.5, '0:22'],
		[1_379_000, '0:22'],
		[1_379_900, '0:23'],
		[1_379_999.9999, '0:23'],
		[1_380_000, '0:23'],
		// 秒を四捨五入してから分を切り捨てる。
		[179_500, '0:03'],
		[5_400_000, '1:30'],
		[37_800_000 / 7, '1:30'],
		[100_000_000 / 3, '9:15'],
		[15_119_600, '4:12'],
		[86_399_999, '24:00'],
		[90_000_000, '25:00'],
		[3_600_059_999, '1000:01']
	])('1 だった時間 %s ms → %s', (ms, text) => {
		expect(formatOnTime(ms)).toBe(text);
	});

	// 0.5 秒ちょうどの境目。一部の値では Excel の表示がずれる（`98:59`・`6:59`・`11:52`）が、
	// 画面は正しい値を出す。
	it.each<[number, string]>([
		[42_779_500, '11:53'],
		[352_799_499, '97:59'],
		[352_799_500, '98:00'],
		[352_799_501, '98:00'],
		[25_199_499, '6:59'],
		[25_199_500, '7:00'],
		[25_199_501, '7:00'],
		[3_599_500, '1:00'],
		[86_399_499.9, '23:59'],
		[86_399_500, '24:00'],
		[1_379_500, '0:23'],
		[1_379_000, '0:22'],
		[90_000_000.25, '25:00']
	])('境目の 1 だった時間 %s ms → %s', (ms, text) => {
		expect(formatOnTime(ms)).toBe(text);
	});

	it('800 時間までの整数時間の前の半秒の境目', () => {
		for (let h = 1; h <= 800; h++) {
			expect(formatOnTime(h * 3_600_000 - 500)).toBe(`${h}:00`);
			expect(formatOnTime(h * 3_600_000 - 501)).toBe(`${h - 1}:59`);
		}
		expect(formatOnTime(0)).toBe('0:00');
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
