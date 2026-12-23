import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
	addDays,
	addReportDayStart,
	defaultApplyFrom,
	describeDayLengthChanges,
	isRefusal,
	listReportDayStarts,
	removeReportDayStart,
	updateReportDayStart
} from './reportDayStarts';

const api = vi.hoisted(() => ({ mode: 'http', httpRequest: vi.fn(), invokeCommand: vi.fn() }));
vi.mock('./setup', () => ({ getBantoMode: () => api.mode }));
vi.mock('./tagRegistryAdmin', () => ({
	httpRequest: api.httpRequest,
	invokeCommand: api.invokeCommand
}));

async function callAll() {
	await listReportDayStarts();
	await addReportDayStart('2026-12-24', '08:30', 1);
	await updateReportDayStart('2026-12-24', '09:00', 2);
	await removeReportDayStart('2026-12-24', 3);
}

describe('帳票の 1 日の始まりの呼び出し', () => {
	beforeEach(() => vi.clearAllMocks());

	it('REST の URL と本文', async () => {
		api.mode = 'http';
		await callAll();
		expect(api.httpRequest.mock.calls).toEqual([
			['/api/report-day-starts', { method: 'GET' }],
			[
				'/api/report-day-starts',
				{ method: 'POST', body: { applyFrom: '2026-12-24', time: '08:30', expectedRevision: 1 } }
			],
			[
				'/api/report-day-starts/2026-12-24',
				{ method: 'PUT', body: { time: '09:00', expectedRevision: 2 } }
			],
			['/api/report-day-starts/2026-12-24?expectedRevision=3', { method: 'DELETE' }]
		]);
	});

	it('デスクトップのコマンドと引数', async () => {
		api.mode = 'tauri';
		await callAll();
		expect(api.invokeCommand.mock.calls).toEqual([
			['report_day_starts_list'],
			[
				'report_day_starts_add',
				{ input: { applyFrom: '2026-12-24', time: '08:30', expectedRevision: 1 } }
			],
			[
				'report_day_starts_update',
				{ applyFrom: '2026-12-24', input: { time: '09:00', expectedRevision: 2 } }
			],
			['report_day_starts_remove', { applyFrom: '2026-12-24', expectedRevision: 3 }]
		]);
	});

	it('誤りはそのまま呼び出し元へ返す', async () => {
		api.mode = 'http';
		const conflict = { body: { kind: 'validation' } };
		api.httpRequest.mockRejectedValueOnce(conflict);
		await expect(addReportDayStart('2026-12-24', '08:30', 1)).rejects.toBe(conflict);
	});
});

describe('失敗の分け方', () => {
	const failure = (kind: string) => ({ body: { kind } });

	it.each(['validation', 'bad_request', 'conflict', 'not_found', 'unauthorized', 'forbidden'])(
		'%s はサーバーが断った',
		(kind) => expect(isRefusal(failure(kind))).toBe(true)
	);

	// 通信断と 5xx の本文の無い応答は `other` で届く。
	it.each(['storage', 'other', 'unknown_kind'])('%s は結果が分からない', (kind) =>
		expect(isRefusal(failure(kind))).toBe(false)
	);

	it('応答の破損や形の無い誤りは結果が分からない', () => {
		for (const error of [new SyntaxError('bad json'), new Error('x'), 'x', {}, null, undefined])
			expect(isRefusal(error)).toBe(false);
	});
});

describe('追加の日付の初期値', () => {
	it('選べる最も早い日と翌日の遅いほう', () => {
		const base = { today: '2026-12-31', starts: [] };
		expect(defaultApplyFrom({ ...base, earliestApplyFrom: null })).toBe('2027-01-01');
		expect(defaultApplyFrom({ ...base, earliestApplyFrom: '2026-12-01' })).toBe('2027-01-01');
		expect(defaultApplyFrom({ ...base, earliestApplyFrom: '2027-02-03' })).toBe('2027-02-03');
	});

	const rows = (...dates: string[]) =>
		dates.map((applyFrom) => ({ applyFrom, time: '08:30', changedAtMs: 0 }));
	const today = '2026-12-30';

	it('明日に行があれば、その次の日', () => {
		const starts = rows('2026-12-31');
		expect(defaultApplyFrom({ today, earliestApplyFrom: null, starts })).toBe('2027-01-01');
	});

	it('連続する日に行があれば、行の無い日まで進める', () => {
		const starts = rows('2026-12-31', '2027-01-01', '2027-01-02', '2027-01-04');
		expect(defaultApplyFrom({ today, earliestApplyFrom: null, starts })).toBe('2027-01-03');
	});

	it('選べる最も早い日に行があれば、その次の日', () => {
		const starts = rows('2027-02-03');
		expect(defaultApplyFrom({ today, earliestApplyFrom: '2027-02-03', starts })).toBe('2027-02-04');
	});
});

describe('長さが変わる日報', () => {
	const row = (applyFrom: string, time: string) => ({ applyFrom, time });

	it('行が無い前の日は 00:00 から', () => {
		expect(describeDayLengthChanges([], '2026-12-24', '08:30')).toEqual([
			'12/23 の日報は 12/23 00:00〜12/24 08:30 になります'
		]);
	});

	it('年と月の境', () => {
		expect(addDays('2028-03-01', -1)).toBe('2028-02-29');
		expect(describeDayLengthChanges([], '2027-01-01', '08:30')).toEqual([
			'12/31 の日報は 12/31 00:00〜1/1 08:30 になります'
		]);
	});

	it('前の日も変更した日なら、その時刻から', () => {
		const starts = [row('2026-12-22', '06:00'), row('2026-12-23', '08:30')];
		expect(describeDayLengthChanges(starts, '2026-12-24', '00:00')).toEqual([
			'12/23 の日報は 12/23 08:30〜12/24 00:00 になります'
		]);
	});

	it('後に行があれば、その前の日の長さも変わる', () => {
		const starts = [row('2027-01-10', '06:00')];
		expect(describeDayLengthChanges(starts, '2026-12-24', '08:30')).toEqual([
			'12/23 の日報は 12/23 00:00〜12/24 08:30 になります',
			'1/9 の日報は 1/9 08:30〜1/10 06:00 になります'
		]);
	});

	it('翌日に行があれば、適用開始日の日報も変わる', () => {
		const starts = [row('2026-12-25', '06:00')];
		expect(describeDayLengthChanges(starts, '2026-12-24', '08:30')).toEqual([
			'12/23 の日報は 12/23 00:00〜12/24 08:30 になります',
			'12/24 の日報は 12/24 08:30〜12/25 06:00 になります'
		]);
	});

	it('時刻の変更と取り消し', () => {
		const starts = [row('2026-12-20', '06:00'), row('2026-12-24', '08:30')];
		expect(describeDayLengthChanges(starts, '2026-12-24', '09:00')).toEqual([
			'12/23 の日報は 12/23 06:00〜12/24 09:00 になります'
		]);
		expect(describeDayLengthChanges(starts, '2026-12-24', null)).toEqual([
			'12/23 の日報は 12/23 06:00〜12/24 06:00 になります'
		]);
	});

	it('変わらないときは空、入力の途中は null', () => {
		expect(describeDayLengthChanges([], '2026-12-24', '00:00')).toEqual([]);
		expect(describeDayLengthChanges([], '2026-12-2', '08:30')).toBeNull();
		expect(describeDayLengthChanges([], '2026-12-24', '8')).toBeNull();
		expect(describeDayLengthChanges([], '2026-12-24', '')).toBeNull();
	});
});
