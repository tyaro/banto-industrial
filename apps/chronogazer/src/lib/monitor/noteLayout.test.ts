import { describe, expect, it } from 'vitest';
import type { TrendNote } from '#lib/banto/trendNotes.js';
import { layoutNotes, operationId } from './noteLayout';

const note: TrendNote = {
	id: 'first',
	revision: 1,
	tagId: 42,
	tagName: '温度',
	timeMs: 200,
	endMs: null,
	value: 20,
	text: '点検',
	creator: '担当',
	author: '担当',
	recordedAtMs: 300,
	voided: false,
	canEdit: true
};
const range = { startMs: 0, endMs: 1000 };
const yAt = (index: number, value: number | null) => index * 50 + (value ?? 0);

describe('トレンドのメモ', () => {
	it('ペン固有の縦軸と表示時間から位置を求める', () => {
		const [m] = layoutNotes([note], [10, 42], range, 500, 200, 'full', yAt);
		expect(m).toMatchObject({ x: 100, y: 70 });
		const [after] = layoutNotes(
			[note],
			[10, 42],
			{ startMs: 100, endMs: 1100 },
			500,
			200,
			'full',
			yAt
		);
		expect(after.x).toBe(50);
	});
	it('重なりを件数に束ね、拡大と印のみ表示で分ける', () => {
		const notes = [note, { ...note, id: 'next', timeMs: 310 }];
		const group = layoutNotes(notes, [42], range, 500, 200, 'full', yAt);
		expect(group).toHaveLength(1);
		expect(group[0].notes).toEqual(notes);
		expect(layoutNotes(notes, [42], range, 500, 200, 'compact', yAt)).toHaveLength(2);
		expect(
			layoutNotes(notes, [42], { startMs: 100, endMs: 400 }, 500, 200, 'full', yAt)
		).toHaveLength(2);
		expect(layoutNotes(notes, [42], range, 500, 200, 'hidden', yAt)).toEqual([]);
	});
	it('期間が重なるものだけ左端に残し、取消・範囲外・別タグは描かない', () => {
		const period = { ...note, timeMs: -10, endMs: 10 };
		const notes = [
			period,
			{ ...note, timeMs: -10 },
			{ ...note, timeMs: 1000 },
			{ ...note, voided: true },
			{ ...note, tagId: 1 }
		];
		const markers = layoutNotes(notes, [42], range, 80, 60, 'full', yAt);
		expect(markers).toHaveLength(1);
		expect(markers[0]).toMatchObject({ x: 0, left: 0, width: 80, notes: [period] });
	});
	it('操作ごとに UUID v4 を割り振る', () => {
		const id = operationId();
		expect(id).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
		expect(operationId()).not.toBe(id);
	});
});
