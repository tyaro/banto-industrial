import { afterEach, describe, expect, it, vi } from 'vitest';
import type { SessionScope, UiSettingsProvider } from '@banto/admin-core';
import { createDockState, createThreePaneLayoutTarget } from '@banto/dock-svelte';
import { MemoryStorage } from './banto/testing/hubHttp';

// 既定の provider（`getUiSettings()`）は使わない（各テストが代役を渡す）。
vi.mock('./banto/setup', () => ({ getUiSettings: () => undefined }));

import { createHubDockLayoutStore } from './dockLayoutStore';

/**
 * ここで試すのは Hub の決めごと（キー・持ち主・セッションの照合・外形の検証・beforeBaseline の配線）。
 * 保存の口そのもの（debounce・順序・読み込みの勝ち負け）は banto の試験に任せる。
 */

const SETTING_KEY = 'hub.dock.v2.tags';
const LOCAL_KEY = 'banto.dock.v2.tags:acct:1';
const LEGACY_KEY = 'banto.dock.v2.tags.acct%3A1';

function saved(share: number): string {
	return JSON.stringify({
		schema: 1,
		panels: ['left', 'center'],
		layout: { version: 4, floating: [], docked: { share } }
	});
}

function fakeProvider(initial?: string) {
	const values = new Map<string, string>();
	if (initial !== undefined) values.set(SETTING_KEY, initial);
	const set = vi.fn(async (key: string, value: string) => {
		values.set(key, value);
		return { revision: '1' };
	});
	const provider = {
		get: vi.fn(async (key: string) => ({ value: values.get(key) ?? null, revision: '0' })),
		set,
		remove: vi.fn(async () => ({ revision: '0' }))
	} as unknown as UiSettingsProvider;
	return { provider, values, set };
}

/** 部品（`ThreePaneDock`）の代役。復元は `status` を返す（`undefined` は既定）。 */
function fakePane(start: string) {
	let snapshot: unknown = JSON.parse(start);
	return {
		layoutSnapshot: () => snapshot,
		restoreLayout: vi.fn(async (value: unknown) => {
			if (value === undefined) {
				snapshot = JSON.parse(start);
				return { status: 'default', outcome: 'applied' };
			}
			snapshot = typeof value === 'string' ? JSON.parse(value) : value;
			return { status: 'restored', outcome: 'applied' };
		}),
		set(next: string) {
			snapshot = JSON.parse(next);
		}
	};
}

function setup(options: {
	owner?: string | null;
	storage?: MemoryStorage;
	remote?: string;
	session?: () => boolean;
	beforeBaseline?: () => void;
	onLoadError?: (error: unknown) => void;
	/** provider の `get` の差し替え（失敗・遅延の試験用）。 */
	get?: (key: string) => Promise<{ value: string | null; revision: string }>;
}) {
	const storage = options.storage ?? new MemoryStorage();
	const remote = fakeProvider(options.remote);
	if (options.get) remote.provider.get = options.get as never;
	const pane = fakePane(saved(0.2));
	let mounted: ReturnType<typeof fakePane> | undefined;
	const target = createThreePaneLayoutTarget(createDockState(), () => mounted);
	const store = createHubDockLayoutStore('tags', {
		target,
		provider: () => remote.provider,
		storage: storage as unknown as Storage,
		scope: {
			owner: options.owner === undefined ? 'acct:1' : options.owner
		} as unknown as SessionScope,
		isCurrent: () => (options.session ?? (() => true))(),
		...(options.beforeBaseline ? { beforeBaseline: options.beforeBaseline } : {}),
		...(options.onLoadError ? { onLoadError: options.onLoadError } : {})
	});
	return {
		storage,
		remote,
		pane,
		target,
		store,
		mount(status: string) {
			mounted = pane;
			target.attach(status);
		}
	};
}

async function settle(): Promise<void> {
	for (let i = 0; i < 10; i++) await Promise.resolve();
}

afterEach(() => {
	vi.useRealTimers();
});

describe('createHubDockLayoutStore（キー）', () => {
	it('最初の描画には持ち主ごとの写し（banto.dock.v2.<page>:<持ち主>）を使う', () => {
		const storage = new MemoryStorage();
		storage.setItem(LOCAL_KEY, saved(0.3));
		const t = setup({ storage });
		expect(t.target.initialLayout).toBe(saved(0.3));
	});

	it('旧い形の写し（banto.dock.v2.<page>.<持ち主>）は読まない', () => {
		const storage = new MemoryStorage();
		storage.setItem(LEGACY_KEY, saved(0.3));
		const t = setup({ storage });
		expect(t.target.initialLayout).toBeUndefined();
	});

	it('外形の違う写しは使わない（既定で始める）', () => {
		const storage = new MemoryStorage();
		storage.setItem(LOCAL_KEY, '{"schema":2}');
		const t = setup({ storage });
		expect(t.target.initialLayout).toBeUndefined();
	});

	it('持ち主が分からなければ写しを読まず、書きもしない', async () => {
		vi.useFakeTimers();
		const storage = new MemoryStorage();
		storage.setItem('banto.dock.v2.tags', saved(0.3));
		storage.setItem('banto.dock.v2.tags:null', saved(0.3));
		const setItem = vi.spyOn(storage, 'setItem');
		const t = setup({ owner: null, storage });
		expect(t.target.initialLayout).toBeUndefined();
		t.mount('fresh');
		void t.store.commit(JSON.parse(saved(0.4)), 'user');
		await vi.advanceTimersByTimeAsync(600);
		expect(setItem).not.toHaveBeenCalled();
		// 本体（provider）へは書く。
		expect(t.remote.set).toHaveBeenCalledWith(SETTING_KEY, saved(0.4));
	});

	it('利用者の変更は hub.dock.v2.<page> と写しへ書く', async () => {
		vi.useFakeTimers();
		const t = setup({});
		t.mount('fresh');
		await t.store.load();
		const outcome = t.store.commit(JSON.parse(saved(0.4)), 'user');
		await vi.advanceTimersByTimeAsync(600);
		expect(await outcome).toBe('saved');
		expect(t.remote.values.get(SETTING_KEY)).toBe(saved(0.4));
		expect(t.storage.getItem(LOCAL_KEY)).toBe(saved(0.4));
	});

	it('provider の保存値を当てる（外形の違う値は使わず既定へ）', async () => {
		const t = setup({ remote: saved(0.35) });
		t.mount('fresh');
		await t.store.load();
		await settle();
		expect(t.pane.restoreLayout).toHaveBeenCalledWith(saved(0.35));

		const bad = setup({ remote: '{"schema":1,"panels":"x"}' });
		bad.mount('fresh');
		await bad.store.load();
		await settle();
		expect(bad.pane.restoreLayout).not.toHaveBeenCalledWith('{"schema":1,"panels":"x"}');
	});
});

describe('createHubDockLayoutStore（持ち主の照合）', () => {
	it('セッションが替わった後の変更は、provider にも写しにも書かない', async () => {
		vi.useFakeTimers();
		let same = true;
		const t = setup({ session: () => same });
		t.mount('fresh');
		await t.store.load();
		same = false;
		expect(await t.store.commit(JSON.parse(saved(0.4)), 'user')).toBe('dropped');
		await vi.advanceTimersByTimeAsync(600);
		expect(t.remote.set).not.toHaveBeenCalled();
		// 写しはマウント時の既定のまま（替わった後の変更は書かない）。
		expect(t.storage.getItem(LOCAL_KEY)).toBe(saved(0.2));
	});

	it('読んでいる間にセッションが替わったら、読んだ値を当てない', async () => {
		let same = true;
		const t = setup({ remote: saved(0.35), session: () => same });
		t.mount('fresh');
		const loading = t.store.load();
		same = false;
		await loading;
		await settle();
		expect(t.pane.restoreLayout).not.toHaveBeenCalled();
	});
});

describe('createHubDockLayoutStore（banto v11 の読み込み）', () => {
	it('有効な写しがあり GET だけ失敗しても、表示と写しは写しのまま残り、onLoadError は 1 回', async () => {
		const storage = new MemoryStorage();
		storage.setItem(LOCAL_KEY, saved(0.3));
		const onLoadError = vi.fn();
		const t = setup({
			storage,
			onLoadError,
			get: async () => {
				throw new Error('offline');
			}
		});
		expect(t.target.initialLayout).toBe(saved(0.3));
		// 部品は写しから描いた（代役の配置を写しと同じにする）。
		t.pane.set(saved(0.3));
		t.mount('restored');
		await t.store.load();
		await settle();
		// 既定へ上書きしない（表示も写しも写しの値のまま）。
		expect(t.pane.restoreLayout).not.toHaveBeenCalled();
		expect(t.storage.getItem(LOCAL_KEY)).toBe(saved(0.3));
		expect(t.remote.set).not.toHaveBeenCalled();
		expect(onLoadError).toHaveBeenCalledTimes(1);
	});

	it('GET が遅い間の利用者の変更は、遅れて届いた答えで巻き戻らず書かれる', async () => {
		vi.useFakeTimers();
		let release: (v: { value: string | null; revision: string }) => void = () => {};
		const t = setup({
			get: () =>
				new Promise((resolve) => {
					release = resolve;
				})
		});
		t.mount('fresh');
		const loading = t.store.load();
		const outcome = t.store.commit(JSON.parse(saved(0.4)), 'user');
		release({ value: saved(0.35), revision: '0' });
		await loading;
		await vi.advanceTimersByTimeAsync(600);
		expect(await outcome).toBe('saved');
		// 答え（0.35）は当てない。利用者の配置が書かれる。
		expect(t.pane.restoreLayout).not.toHaveBeenCalledWith(saved(0.35));
		expect(t.remote.set).toHaveBeenCalledWith(SETTING_KEY, saved(0.4));
		expect(t.storage.getItem(LOCAL_KEY)).toBe(saved(0.4));
	});
});

describe('createHubDockLayoutStore（beforeBaseline）', () => {
	it('既定で始めたときだけ呼び、直した配置は基準になって書かれない', async () => {
		vi.useFakeTimers();
		const ref: { t?: ReturnType<typeof setup> } = {};
		const beforeBaseline = vi.fn(() => ref.t?.pane.set(saved(0.9)));
		const t = setup({ beforeBaseline });
		ref.t = t;
		t.mount('fresh');
		expect(beforeBaseline).toHaveBeenCalledTimes(1);
		// 部品が直した配置を報告しても、基準と同じなので書かない。
		expect(await t.store.commit(JSON.parse(saved(0.9)), 'user')).toBe('unchanged');
		await vi.advanceTimersByTimeAsync(600);
		expect(t.remote.set).not.toHaveBeenCalled();
	});

	it('写し（保存値）から始めたときは呼ばない', () => {
		const storage = new MemoryStorage();
		storage.setItem(LOCAL_KEY, saved(0.3));
		const beforeBaseline = vi.fn();
		const t = setup({ storage, beforeBaseline });
		t.mount('restored');
		expect(beforeBaseline).not.toHaveBeenCalled();
	});
});
