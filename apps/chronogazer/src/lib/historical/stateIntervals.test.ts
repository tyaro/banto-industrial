import { describe, expect, it } from 'vitest';
import { dateInput, duration, isStateTag, localStamp, stateQuery } from './stateIntervals.js';

const initial = { startMs: 0, endMs: 1 };
const query = (values: string) =>
	stateQuery(7, '2026-05-01T00:00', '2026-05-01T00:01', values, initial);

describe('状態区間の照会', () => {
	it('ビットと整数型を一覧に載せる', () => {
		for (const dataType of ['bit', 'u16', 'i16', 'u32', 'i32', 'u64', 'i64'] as const)
			expect(isStateTag({ dataType })).toBe(true);
		expect(isStateTag({ dataType: 'f32' })).toBe(false);
		expect(isStateTag({ dataType: 'f64' })).toBe(false);
	});
	it('日をまたぐ 1 ms も丸めず、終了を含めない', () => {
		const midnight = new Date(2026, 4, 1).getTime();
		const from = dateInput(midnight - 1);
		expect(from).toBe('2026-04-30T23:59:59.999');
		expect(localStamp(midnight)).toMatch(/^2026-05-01 00:00:00\.000 [+-]\d\d:\d\d$/);
		expect(stateQuery(1, from, '2026-05-01T00:00', '1, -2、0', initial)).toEqual({
			tagId: 1,
			fromMs: midnight - 1,
			toMs: midnight,
			runningValues: [1, -2, 0]
		});
		expect(duration(90061001)).toBe('25:01:01.001');
		expect(duration(31 * 86400000)).toBe('744:00:00.000');
	});
	it('31 日ちょうどまで受け付け、逆転・空期間・無効な日付を拒否する', () => {
		const start = new Date(2026, 4, 1).getTime();
		const limit = 31 * 86400000;
		const check = (end: number) => stateQuery(1, dateInput(start), dateInput(end), '1', initial);
		expect(check(start + limit)).toMatchObject({ toMs: start + limit });
		for (const diff of [-1, 0, limit + 1]) expect(typeof check(start + diff)).toBe('string');
		expect(typeof stateQuery(1, '2026-04-31T00:00', '2026-05-02T00:00', '1', initial)).toBe(
			'string'
		);
	});
	it('運転値は 1〜256 個の重複しない安全な整数', () => {
		const many = Array.from({ length: 256 }, (_, i) => i).join(',');
		expect(query(many)).toMatchObject({ tagId: 7 });
		expect(query('-9007199254740991,9007199254740991')).toMatchObject({
			runningValues: [Number.MIN_SAFE_INTEGER, Number.MAX_SAFE_INTEGER]
		});
		for (const bad of [
			'',
			',1',
			'1,',
			'1,,2',
			'1,01',
			'1.5',
			'2e3',
			'0x10',
			'-9007199254740992',
			'9007199254740992',
			many + ',256'
		])
			expect(typeof query(bad)).toBe('string');
	});
});
