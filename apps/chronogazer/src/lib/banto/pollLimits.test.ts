import { afterEach, describe, expect, it, vi } from 'vitest';
import { isPollGenerationCurrent, isPollResultFresh, runWithLimit } from './pollLimits';

/** テスト用の上限（ms）。 */
const LIMIT_MS = 90000;

describe('isPollResultFresh', () => {
	it('明示操作が割り込んでいなければ適用する', () => {
		expect(isPollResultFresh(3, 3)).toBe(true);
	});

	it('待っている間に明示操作の結果が入っていたら捨てる（状態を巻き戻さない）', () => {
		// 接続の前に飛ばしたポーリングが connect() の応答より後に着く場合。
		expect(isPollResultFresh(3, 4)).toBe(false);
	});

	it('view を返さない明示操作（選択の保存）でも番号を進めれば古い応答を捨てられる', () => {
		// 保存は 204 で view を返さないが、設定も購読も変える明示操作。
		// 番号を進めないと、保存中に飛んでいたポーリング応答が保存後に
		// 受け入れられ、古いタグの値と「受信中」を表示してしまう。
		let applied = 0;
		const sentBeforeSave = applied;

		applied += 1; // saveSelection() の beginExplicitChange()
		expect(isPollResultFresh(sentBeforeSave, applied)).toBe(false);

		applied += 1; // 保存後に取り直した購読状態の反映
		expect(isPollResultFresh(sentBeforeSave, applied)).toBe(false);

		// 反映後に送ったポーリングは当然受け入れる。
		const sentAfterSave = applied;
		expect(isPollResultFresh(sentAfterSave, applied)).toBe(true);
	});
});

describe('isPollGenerationCurrent', () => {
	it('停止を跨いでいなければ適用も予約もしてよい', () => {
		expect(isPollGenerationCurrent(2, 2)).toBe(true);
	});

	it('停止（や停止→再開）を跨いだ応答は自分のものではない', () => {
		// タブを隠した瞬間に飛んでいた要求が再表示後に解決する場合。ここで
		// 次のタイマを張ると、再開後のループと二重に回り続ける。
		expect(isPollGenerationCurrent(2, 3)).toBe(false);
	});
});

describe('runWithLimit（上限付きの往復）', () => {
	afterEach(() => {
		vi.useRealTimers();
	});

	/** 解決も reject もしない往復（応答が返らないアプリ）。 */
	function neverSettles<T>(): {
		run: (signal: AbortSignal) => Promise<T>;
		signal: () => AbortSignal | null;
		resolveLate: (value: T) => void;
	} {
		let captured: AbortSignal | null = null;
		let settle: ((value: T) => void) | null = null;
		const pending = new Promise<T>((resolve) => {
			settle = resolve;
		});
		return {
			run: (signal) => {
				captured = signal;
				return pending;
			},
			signal: () => captured,
			resolveLate: (value) => settle?.(value)
		};
	}

	it('上限を過ぎても返ってこない操作は timedOut になる（ここで戻るから busy が降りる）', async () => {
		vi.useFakeTimers();
		const { run, signal } = neverSettles<void>();
		const pending = runWithLimit(run, LIMIT_MS);

		// 上限の手前では、まだ何も決まっていない = 正当に遅い操作を見限らない。
		await vi.advanceTimersByTimeAsync(LIMIT_MS - 1);
		let settled = false;
		void pending.then(() => {
			settled = true;
		});
		await Promise.resolve();
		expect(settled).toBe(false);

		await vi.advanceTimersByTimeAsync(1);
		expect((await pending).kind).toBe('timedOut');
		// REST 経路は実際に往復を畳む（Tauri の invoke は中断できない）。
		expect(signal()?.aborted).toBe(true);
	});

	it('打ち切ったあとに遅れて解決しても ok にはしない（画面を書き換えさせない）', async () => {
		vi.useFakeTimers();
		const { run, resolveLate } = neverSettles<string>();
		const pending = runWithLimit(run, LIMIT_MS);
		await vi.advanceTimersByTimeAsync(LIMIT_MS);
		expect((await pending).kind).toBe('timedOut');

		resolveLate('遅れて届いた応答');
		await vi.advanceTimersByTimeAsync(1000);
		expect((await pending).kind).toBe('timedOut');
	});

	it('上限内に解決すれば通常どおり ok、reject は失敗の中身を運ぶ failed', async () => {
		vi.useFakeTimers();
		const ok = await runWithLimit(async () => 'view', LIMIT_MS);
		expect(ok).toEqual({ kind: 'ok', value: 'view' });

		const boom = new Error('boom');
		const failed = await runWithLimit(async () => {
			throw boom;
		}, LIMIT_MS);
		// 明示操作は既存のエラー文言（`errorMessage()`）をそのまま出せること。
		expect(failed).toEqual({ kind: 'failed', error: boom });
	});
});
