import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('./setup', () => ({ CSRF_HEADER: { 'X-Banto-Client': 'banto' } }));
vi.mock('@banto/admin-core', () => ({
	getAuthProvider: () => ({ getToken: () => 'test-token' }),
	ProviderError: class ProviderError extends Error {}
}));

import { AdminFeed } from './opcuaAdminFeed';

type List = string;

describe('一覧の読み直し', () => {
	beforeEach(() => vi.useFakeTimers());
	afterEach(() => vi.useRealTimers());

	/** 呼ばれた順に、あとから応答を返せる読込み。 */
	function setup() {
		const replies: ((list: List) => void)[] = [];
		const signals: AbortSignal[] = [];
		const shown: List[] = [];
		const errors: string[] = [];
		const feed = new AdminFeed<List>({
			load: (signal) => {
				signals.push(signal);
				return new Promise((resolve) => replies.push(resolve));
			},
			onList: (list) => shown.push(list),
			onError: (message) => errors.push(message)
		});
		const reply = async (index: number, list: List) => {
			replies[index](list);
			await vi.advanceTimersByTimeAsync(0);
		};
		return { feed, signals, shown, errors, reply };
	}
	const before = '操作の前';
	const after = '操作の後';

	it('操作の前に始まった古い一覧は捨て、操作の後にすぐ読み直す', async () => {
		const { feed, signals, shown, reply } = setup();
		feed.start(false);
		feed.setChanging(true);
		expect(signals[0].aborted).toBe(true);
		await vi.advanceTimersByTimeAsync(60_000);
		expect(signals).toHaveLength(1);

		feed.setChanging(false);
		expect(signals).toHaveLength(2);
		await reply(1, after);
		await reply(0, before);
		expect(shown).toEqual([after]);
	});

	it('10 秒ごとに、前の応答を待ってから読み直す。期限は 10 秒', async () => {
		const { feed, signals, errors, reply } = setup();
		feed.start(false);
		await vi.advanceTimersByTimeAsync(9_000);
		expect(signals).toHaveLength(1);
		await reply(0, before);
		await vi.advanceTimersByTimeAsync(9_999);
		expect(signals).toHaveLength(1);
		await vi.advanceTimersByTimeAsync(1);
		expect(signals).toHaveLength(2);
		await vi.advanceTimersByTimeAsync(10_000);
		expect(signals[1].aborted).toBe(true);
		expect(errors).toEqual(['時間内に応答がありませんでした']);
		feed.stop();
	});

	it('隠れている間は止め、戻ったらすぐ読む。離れた後の応答は届かない', async () => {
		const { feed, signals, shown, reply } = setup();
		feed.start(true);
		await vi.advanceTimersByTimeAsync(60_000);
		expect(signals).toHaveLength(0);
		feed.setHidden(false);
		expect(signals).toHaveLength(1);
		feed.stop();
		await reply(0, before);
		// 離れた後に操作が終わっても、読み直しは再開しない。
		feed.setChanging(true);
		feed.setChanging(false);
		await vi.advanceTimersByTimeAsync(60_000);
		expect(shown).toEqual([]);
		expect(signals).toHaveLength(1);
	});

	it('ページの表示に合わせて動き、離れたら止まる', async () => {
		const { feed, signals } = setup();
		const page = Object.assign(new EventTarget(), { hidden: true });
		const unfollow = feed.follow(page as unknown as Document);
		expect(signals).toHaveLength(0);
		page.hidden = false;
		page.dispatchEvent(new Event('visibilitychange'));
		expect(signals).toHaveLength(1);
		unfollow();
		expect(signals[0].aborted).toBe(true);
		page.dispatchEvent(new Event('visibilitychange'));
		await vi.advanceTimersByTimeAsync(60_000);
		expect(signals).toHaveLength(1);
	});
});
