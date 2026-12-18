import { beforeEach, describe, expect, it, vi } from 'vitest';
import { loadOutputNotes, NoteOutputError } from './noteOutput';

const mocks = vi.hoisted(() => ({ list: vi.fn(), demo: false }));
vi.mock('#lib/banto/trendNotes.js', () => ({ trendNotes: { list: mocks.list } }));
vi.mock('#lib/banto/environment.js', () => ({ isDemoBuild: () => mocks.demo }));

describe('出力用メモ', () => {
	beforeEach(() => {
		mocks.list.mockReset();
		mocks.demo = false;
	});
	it('タグを重複なく16件ずつ照会し、範囲内と左端に掛かるメモを時刻順に返す', async () => {
		const first = { id: 'n1', tagId: 17, timeMs: 5, endMs: 10 };
		const second = { id: 'n2', tagId: 2, timeMs: 19, endMs: null };
		mocks.list
			.mockResolvedValueOnce({
				notes: [second, { ...second, timeMs: 20 }, { ...second, voided: true }],
				more: false
			})
			.mockResolvedValueOnce({ notes: [first, { ...first, endMs: 9 }], more: false });
		const ids = Array.from({ length: 16 }, (_, i) => i + 1);
		expect(await loadOutputNotes([...ids, 1, 17], 10, 20)).toEqual([first, second]);
		expect(mocks.list.mock.calls).toEqual([
			[{ tagIds: ids, fromMs: 10, toMs: 19, includeVoided: false, forOutput: true }],
			[{ tagIds: [17], fromMs: 10, toMs: 19, includeVoided: false, forOutput: true }]
		]);
	});
	it('2回目の結果が上限に達したときも途中までの結果を出さない', async () => {
		mocks.list
			.mockResolvedValueOnce({ notes: [], more: false })
			.mockResolvedValueOnce({ notes: [], more: true });
		await expect(
			loadOutputNotes(
				Array.from({ length: 17 }, (_, i) => i + 1),
				0,
				100
			)
		).rejects.toThrow('出力期間を短く');
	});
	it('同じタグ・同時刻の 5000 件は一度に取得し、別の組と合計して超過すれば出力しない', async () => {
		const notes = Array.from({ length: 5000 }, (_, i) => ({ id: String(i), timeMs: 1, tagId: 1 }));
		mocks.list.mockResolvedValueOnce({ notes, more: false });
		expect(await loadOutputNotes([1], 0, 10)).toHaveLength(5000);
		expect(mocks.list).toHaveBeenCalledTimes(1);
		mocks.list
			.mockResolvedValueOnce({ notes, more: false })
			.mockResolvedValueOnce({ notes: [{ id: 'extra', timeMs: 1, tagId: 17 }], more: false });
		await expect(
			loadOutputNotes(
				Array.from({ length: 17 }, (_, i) => i + 1),
				0,
				10
			)
		).rejects.toThrow('5000 件');
	});
	it('途中の組で 10 秒経過したら全体を打ち切り、遅れた応答でも次の組へ進まない', async () => {
		vi.useFakeTimers();
		try {
			const response = { notes: [{ id: 'one', timeMs: 1, tagId: 1 }], more: false };
			let resolveLate!: (value: typeof response) => void;
			const late = new Promise<typeof response>((resolve) => {
				resolveLate = resolve;
			});
			mocks.list.mockResolvedValueOnce(response).mockReturnValueOnce(late);
			const output = loadOutputNotes(
				Array.from({ length: 33 }, (_, i) => i + 1),
				0,
				10
			);
			const rejected = expect(output).rejects.toThrow(NoteOutputError);
			await vi.advanceTimersByTimeAsync(9999);
			expect(vi.getTimerCount()).toBe(1);
			await vi.advanceTimersByTimeAsync(1);
			await rejected;
			await expect(output).rejects.toThrow('タイムアウト');
			resolveLate(response);
			await vi.advanceTimersByTimeAsync(0);
			expect(mocks.list).toHaveBeenCalledTimes(2);
			expect(vi.getTimerCount()).toBe(0);
		} finally {
			vi.useRealTimers();
		}
	});
	it('空の範囲、タグなし、Pages デモでは照会しない', async () => {
		expect(await loadOutputNotes([], 10, 20)).toEqual([]);
		expect(await loadOutputNotes([1], 10, 10)).toEqual([]);
		mocks.demo = true;
		expect(await loadOutputNotes([1], 10, 20)).toEqual([]);
		expect(mocks.list).not.toHaveBeenCalled();
	});
});
