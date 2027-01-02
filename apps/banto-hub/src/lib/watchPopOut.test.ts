import { describe, expect, it } from 'vitest';
import {
	canPopOutPanel,
	cssColorToHex,
	createLayoutSaveWatch,
	panelPopOutLocalStorage,
	panelSessionAction,
	panelWindowGate,
	panelWindowKind,
	panelWindowTitle,
	popOutStorageKey,
	shouldReloadOnResubscribe,
	shouldRetryStaleReload,
	unknownIdsToReload
} from './watchPopOut';

describe('どのパネルを別窓に出せるか', () => {
	it('watch だけ出せる', () => {
		expect(canPopOutPanel('watch')).toBe(true);
		for (const id of ['log', 'left', 'right', 'center', '', 'Watch']) {
			expect(canPopOutPanel(id)).toBe(false);
		}
	});
});

describe('パネルの窓が描くもの', () => {
	it('watch 以外は unknown で、題名は id のまま', () => {
		expect(panelWindowKind('watch')).toBe('watch');
		expect(panelWindowKind('log')).toBe('unknown');
		expect(panelWindowTitle('watch')).toBe('見張り');
		expect(panelWindowTitle('log')).toBe('log');
	});

	it('セッションの状態に応じて本文を決める（未ログインでもログイン画面へは送らない）', () => {
		expect(panelWindowGate('watch', 'checking')).toBe('checking');
		expect(panelWindowGate('watch', 'unauthenticated')).toBe('login-required');
		expect(panelWindowGate('watch', 'unverified')).toBe('unverified');
		expect(panelWindowGate('watch', 'ok')).toBe('watch');
	});

	it('確かめた世代と今の世代が違えば、ok でも見張りを描かない（別の利用者に前の行を見せない）', () => {
		expect(panelWindowGate('watch', 'ok', { checked: 3, current: 3 })).toBe('watch');
		expect(panelWindowGate('watch', 'ok', { checked: 3, current: 4 })).toBe('checking');
		expect(panelWindowGate('watch', 'ok', { checked: null, current: 4 })).toBe('checking');
		// ログインが要る・確かめられない、はそのまま出す。
		expect(panelWindowGate('watch', 'unauthenticated', { checked: 3, current: 4 })).toBe(
			'login-required'
		);
	});

	it('知らない id はセッションに関わらず使えない', () => {
		for (const auth of ['checking', 'ok', 'unauthenticated', 'unverified'] as const) {
			expect(panelWindowGate('log', auth)).toBe('unknown-panel');
		}
	});
});

describe('出した id の記憶', () => {
	function fakeStorage(initial: Record<string, string> = {}) {
		const map = new Map(Object.entries(initial));
		return {
			map,
			getItem: (k: string) => map.get(k) ?? null,
			setItem: (k: string, v: string) => void map.set(k, v),
			removeItem: (k: string) => void map.delete(k)
		};
	}

	it('保存した id を読み、空にすると項目を消す', () => {
		const s = fakeStorage();
		const mem = panelPopOutLocalStorage('k', s);
		expect(mem.load()).toEqual([]);
		mem.save(['watch']);
		expect(s.map.get('k')).toBe('["watch"]');
		expect(mem.load()).toEqual(['watch']);
		mem.save([]);
		expect(s.map.has('k')).toBe(false);
	});

	it('配列でない・文字列でない要素は読まない', () => {
		expect(panelPopOutLocalStorage('k', fakeStorage({ k: '{"a":1}' })).load()).toEqual([]);
		expect(panelPopOutLocalStorage('k', fakeStorage({ k: '["watch",1,null]' })).load()).toEqual([
			'watch'
		]);
	});

	it('持ち主が分からないときは覚えない', () => {
		expect(popOutStorageKey(null)).toBeNull();
		expect(popOutStorageKey('acct:1')).toBe('banto.popout.v1.tags:acct:1');
	});
});

describe('createLayoutSaveWatch', () => {
	it('next() の後に保存された報告で true になる', async () => {
		const w = createLayoutSaveWatch();
		w.track(Promise.resolve('saved'));
		let resolved = false;
		const p = w.next().then((v) => {
			resolved = v;
		});
		await Promise.resolve();
		expect(resolved).toBe(false); // 呼ぶ前の報告では解けない
		w.track(Promise.resolve('failed'));
		await Promise.resolve();
		expect(resolved).toBe(false); // 保存されなかった報告でも解けない
		w.track(Promise.resolve('saved'));
		await p;
		expect(resolved).toBe(true);
	});
});

describe('cssColorToHex', () => {
	it('#rrggbb・#rgb・rgb() を #rrggbb にする', () => {
		expect(cssColorToHex('#1A2b3C')).toBe('#1a2b3c');
		expect(cssColorToHex(' #abc ')).toBe('#aabbcc');
		expect(cssColorToHex('rgb(255, 0, 16)')).toBe('#ff0010');
		expect(cssColorToHex('rgb(1 2 3)')).toBe('#010203');
		expect(cssColorToHex('rgba(1, 2, 3, 1)')).toBe('#010203');
		expect(cssColorToHex('rgb(1 2 3 / 100%)')).toBe('#010203');
	});
	it('読めない・透けている・範囲外は undefined', () => {
		expect(cssColorToHex('')).toBeUndefined();
		expect(cssColorToHex(null)).toBeUndefined();
		expect(cssColorToHex('var(--x)')).toBeUndefined();
		expect(cssColorToHex('#12345')).toBeUndefined();
		expect(cssColorToHex('#12345678')).toBeUndefined();
		expect(cssColorToHex('rgb(256, 0, 0)')).toBeUndefined();
		expect(cssColorToHex('rgba(1, 2, 3, 0.5)')).toBeUndefined();
		expect(cssColorToHex('hsl(0 0% 0%)')).toBeUndefined();
	});
});

describe('未知の id でタグ一覧を読み直すか', () => {
	const base = { lastUnknown: new Set<number>(), lastReloadAt: null, now: 100_000 };
	it('未知の id が無ければ読まない', () => {
		expect(unknownIdsToReload({ ...base, watchIds: [1, 2], knownIds: new Set([1, 2]) })).toBeNull();
	});
	it('新しい未知の id があれば読み、その集合を返す', () => {
		const r = unknownIdsToReload({ ...base, watchIds: [1, 9], knownIds: new Set([1]) });
		expect([...(r ?? [])]).toEqual([9]);
	});
	it('同じ未知の集合では読まない（消されたタグ）', () => {
		expect(
			unknownIdsToReload({
				...base,
				watchIds: [1, 9],
				knownIds: new Set([1]),
				lastUnknown: new Set([9]),
				lastReloadAt: 0
			})
		).toBeNull();
	});
	it('新しい id が増えても最短の間隔の中なら読まない', () => {
		const input = {
			...base,
			watchIds: [9, 10],
			knownIds: new Set<number>(),
			lastUnknown: new Set([9]),
			lastReloadAt: 98_000
		};
		expect(unknownIdsToReload(input)).toBeNull();
		expect(unknownIdsToReload({ ...input, now: 103_500 })).not.toBeNull();
	});
	it('読み直しが失敗して前の集合に戻したら、間隔の後に同じ id で再び読む', () => {
		const input = {
			...base,
			watchIds: [1, 9],
			knownIds: new Set([1]),
			lastUnknown: new Set<number>(),
			lastReloadAt: 100_000
		};
		expect(unknownIdsToReload({ ...input, now: 102_000 })).toBeNull();
		const r = unknownIdsToReload({ ...input, now: 106_000 });
		expect([...(r ?? [])]).toEqual([9]);
	});
});

describe('確かめたセッションの世代が動いたか', () => {
	it('確かめ中（null）・同じ世代は触らない', () => {
		expect(panelSessionAction(null, 3)).toBe('keep');
		expect(panelSessionAction(3, 3)).toBe('keep');
	});
	it('世代が動いたら中身を外して確かめ直す（失効・別の持ち主）', () => {
		expect(panelSessionAction(3, 4)).toBe('recheck');
		expect(panelSessionAction(0, 1)).toBe('recheck');
	});
});

describe('購読の再開でタグ一覧を読み直すか', () => {
	it('止まっていた → 動き出したときだけ読み直す', () => {
		expect(shouldReloadOnResubscribe(false, true)).toBe(true);
	});
	it('最初の評価・動き続け・止まる・止まり続けるは読み直さない', () => {
		expect(shouldReloadOnResubscribe(null, true)).toBe(false);
		expect(shouldReloadOnResubscribe(null, false)).toBe(false);
		expect(shouldReloadOnResubscribe(true, true)).toBe(false);
		expect(shouldReloadOnResubscribe(true, false)).toBe(false);
		expect(shouldReloadOnResubscribe(false, false)).toBe(false);
	});
});

describe('再開時の読み直しの再試行', () => {
	it('未成功で走っていなければ再試行する', () => {
		expect(shouldRetryStaleReload(true, false)).toBe(true);
	});
	it('成功済み・走っている最中は再試行しない', () => {
		expect(shouldRetryStaleReload(false, false)).toBe(false);
		expect(shouldRetryStaleReload(true, true)).toBe(false);
		expect(shouldRetryStaleReload(false, true)).toBe(false);
	});
});

describe('panelWindowGate: パスワードの変更が必要な人', () => {
	it('中身を出さず案内する', () => {
		expect(panelWindowGate('watch', 'passwordChange', { checked: 1, current: 1 })).toBe(
			'password-change'
		);
		expect(panelWindowGate('other', 'passwordChange')).toBe('unknown-panel');
	});
});
