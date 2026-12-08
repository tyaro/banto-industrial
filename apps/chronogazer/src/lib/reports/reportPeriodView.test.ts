import { describe, expect, it } from 'vitest';
import type { ComputedItem, ReportCell, ReportNote } from '#lib/banto/reportsAdmin.js';
import {
	IN_PROGRESS_MARK,
	currentFiscalYearLocal,
	dayRowLabel,
	fiscalPeriodLabel,
	fiscalYearOf,
	isInProgress,
	monthRowLabel,
	noteView,
	parseMonth,
	parseYear,
	progressPercent,
	resolveMonth,
	resolveYearParam,
	rowCellView,
	rowPhase,
	shiftMonth,
	shiftYear
} from './reportPeriodView';

const item: ComputedItem = {
	tagId: 1,
	heading: 'x',
	aggregation: 'average',
	unit: null,
	decimals: 1,
	cells: [],
	tail: { max: null, min: null, avg: null, sum: null }
};
const row = { startMs: 1000, endMs: 5000 };

function cell(over: Partial<ReportCell>): ReportCell {
	return { value: 1.5, state: 'partial', validMs: 1000, ...over };
}

describe('進行中の行', () => {
	it('前・頭ちょうど・中・境ちょうど・後', () => {
		expect(rowPhase(row, 999)).toBe('future');
		expect(rowPhase(row, 1000)).toBe('current');
		expect(rowPhase(row, 4999)).toBe('current');
		expect(rowPhase(row, 5000)).toBe('past');
		expect(rowPhase(row, 9000)).toBe('past');
		expect(isInProgress(row, 3000)).toBe(true);
		expect(isInProgress(row, 5000)).toBe(false);
	});

	it('割合は切り捨て・100% で頭打ち・経過 0 以下は出さない', () => {
		expect(progressPercent(1500, 1000, 4000)).toBe(50);
		expect(progressPercent(1999, 1000, 4000)).toBe(66);
		expect(progressPercent(9999, 1000, 4000)).toBe(100);
		expect(progressPercent(0, 1000, 4000)).toBe(0);
		expect(progressPercent(100, 1000, 1000)).toBeNull();
		expect(progressPercent(100, 1000, 500)).toBeNull();
		expect(progressPercent(Number.NaN, 1000, 4000)).toBeNull();
	});

	it('進行中の partial だけ「途中」にする', () => {
		const v = rowCellView(cell({ validMs: 1000 }), item, row, 3000);
		expect(v.mark).toBe(IN_PROGRESS_MARK);
		expect(v.description).toBe('進行中の行です（経過した時間に対する記録の割合 50%）');
		expect(v.text).toBe('1.5');
		expect(v.word).toBe(true);
	});

	it('進行中でも ok・noRecord・過去の partial は今まで通り', () => {
		expect(rowCellView(cell({ state: 'ok' }), item, row, 3000).mark).toBe('');
		const nr = rowCellView(cell({ state: 'noRecord', value: null }), item, row, 3000);
		expect(nr.mark).toBe('記録なし');
		expect(rowCellView(cell({}), item, row, 5000).mark).toBe('＊');
		expect(rowCellView(cell({}), item, row, 500).mark).toBe('＊');
	});

	it('経過 0 では割合なし', () => {
		const v = rowCellView(cell({}), item, row, 1000);
		expect(v.mark).toBe(IN_PROGRESS_MARK);
		expect(v.description).toBe('進行中の行です');
	});

	it('注記は進行中の行の partial だけ分ける', () => {
		const rows = [row, { startMs: 5000, endMs: 9000 }];
		const n = (over: Partial<ReportNote>): ReportNote => ({
			page: 0,
			item: 0,
			kind: 'partial',
			row: 0,
			percent: 50,
			storedUnits: [],
			message: '流量: 一部欠け',
			...over
		});
		expect(noteView(n({}), [], rows, 3000)).toEqual({
			text: '〔進行中〕流量: 一部欠け',
			inProgress: true
		});
		expect(noteView(n({ row: 1 }), [], rows, 3000).inProgress).toBe(false);
		expect(noteView(n({ kind: 'unitDiffers' }), [], rows, 3000).inProgress).toBe(false);
		expect(noteView(n({ row: null }), [], rows, 3000).inProgress).toBe(false);
	});
});

describe('月', () => {
	it('解釈', () => {
		expect(parseMonth('2026-12')).toEqual({ y: 2026, m: 12 });
		for (const bad of ['', '2026-13', '2026-1', 'abc', '2026-00', '1969-12', '9001-01']) {
			expect(parseMonth(bad)).toBeNull();
		}
		expect(parseMonth(null)).toBeNull();
	});
	it('前月・翌月は年をまたぐ', () => {
		expect(shiftMonth('2026-01', -1)).toBe('2025-12');
		expect(shiftMonth('2026-12', 1)).toBe('2027-01');
		expect(shiftMonth('2026-03', 12)).toBe('2027-03');
		expect(shiftMonth('1970-01', -1)).toBeNull();
		expect(shiftMonth('9000-12', 1)).toBeNull();
		expect(shiftMonth('bad', 1)).toBeNull();
	});
	it('省略だけ今月・空は不正', () => {
		const now = new Date(2026, 11, 8, 12).getTime();
		expect(resolveMonth(null, now)).toEqual({ ok: true, month: '2026-12' });
		expect(resolveMonth('', now)).toEqual({ ok: false, raw: '' });
		expect(resolveMonth('2026-13', now)).toEqual({ ok: false, raw: '2026-13' });
	});
	it('行見出し', () => {
		expect(dayRowLabel({ date: '2026-12-01', weekday: 2 })).toBe('1 日（火）');
		expect(dayRowLabel({ date: '2026-12-06', weekday: 0 })).toBe('6 日（日）');
		expect(dayRowLabel({ date: '2026-12-12', weekday: 6 })).toBe('12 日（土）');
	});
});

describe('年度', () => {
	it('始まりの月 4 は 3 月が前の年・4 月がその年、1 は暦年', () => {
		expect(fiscalYearOf(2026, 3, 4)).toBe(2025);
		expect(fiscalYearOf(2026, 4, 4)).toBe(2026);
		expect(fiscalYearOf(2026, 12, 4)).toBe(2026);
		expect(fiscalYearOf(2026, 1, 1)).toBe(2026);
		expect(fiscalYearOf(2026, 12, 1)).toBe(2026);
		expect(fiscalYearOf(2026, 1, 10)).toBe(2025);
	});
	it('端末の今日と始まりの月（無ければ 4）', () => {
		const mar = new Date(2026, 2, 31, 12).getTime();
		expect(currentFiscalYearLocal(mar, 4)).toBe(2025);
		expect(currentFiscalYearLocal(mar, null)).toBe(2025);
		expect(currentFiscalYearLocal(mar, 1)).toBe(2026);
		expect(currentFiscalYearLocal(mar, 13)).toBe(2025);
	});
	it('年の解釈と範囲', () => {
		expect(parseYear('2026')).toBe(2026);
		for (const bad of ['', '202', 'abc', '1969', '9001', '20260', ' 2026']) {
			expect(parseYear(bad)).toBeNull();
		}
		expect(shiftYear(2026, 1)).toBe(2027);
		expect(shiftYear(1970, -1)).toBeNull();
		expect(shiftYear(9000, 1)).toBeNull();
	});
	it('year の省略・不正', () => {
		expect(resolveYearParam(null)).toEqual({ kind: 'omitted' });
		expect(resolveYearParam('2026')).toEqual({ kind: 'ok', year: 2026 });
		expect(resolveYearParam('')).toEqual({ kind: 'bad', raw: '' });
		expect(resolveYearParam('202')).toEqual({ kind: 'bad', raw: '202' });
	});
	it('行見出しと期間', () => {
		const rows = [
			{ year: 2026, month: 4 },
			{ year: 2027, month: 3 }
		];
		expect(monthRowLabel(rows[1])).toBe('2027 年 3 月');
		expect(fiscalPeriodLabel(2026, rows)).toBe('2026 年度（2026 年 4 月〜2027 年 3 月）');
		expect(fiscalPeriodLabel(2026, [])).toBe('2026 年度');
	});
});
