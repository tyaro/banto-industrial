/**
 * `setup.ts` の `bantoReady` が起動時の環境判定（banto v3.0.0 #286、I2c）を
 * 本当に使っているかの確認。判定そのもの（`probeBackend` の 2 値と
 * `resolveStartupTarget` の流れ）は admin-template の写しの
 * `startup.test.ts` が固定している。ここは chronogazer の合成ルート
 * （`setup.ts`）を、**本物の** `environment.ts` / `startup.ts` /
 * `startupState.svelte.ts` の上で動かし、次を見る:
 *
 * - LAN/REST のビルドで `/api/auth/check` に一時的に届かない（fetch の例外・
 *   逆プロキシの `503`・Banto の本文を持たない `500`）とき、offline の模擬に落ちない。
 *   `initBanto` を呼ばずに起動待ちのまま「サーバーに接続できません」になり、
 *   届くようになってから「再接続」すると server になる。以前の
 *   `isEmbeddedServer()` はこの 3 つを全部「サーバー無し」と読んで demo
 *   （メモリ上の空データ）に落ち、二度と戻らなかった。
 * - `VITE_BANTO_DEMO=1` のビルド（GitHub Pages のデモ、docs/demo-pages-design.md §3.1）は、
 *   タブの中の模擬（`#lib/demo/`）を入れ終えてから、probe せずに `server` の provider で起動する。
 *   トークンはメモリだけ（`storage: 'memory'`、banto#838）で、模擬の login で得てから `initBanto` へ進む。
 *   模擬の初期化・login が失敗したら通常の provider を作らずに reject する。
 * - 同じオリジンが `404`（静的ホスト・`vite dev`）と答えたときも届かない扱い（旧 demo は
 *   消した、docs/demo-pages-design.md §3.2）: 起動待ちのまま「サーバーに接続できません」。
 *
 * `initBanto` / `connectEvents` だけ差し替える（プロバイダーの配線そのもの
 * ではなく、どの経路を選んだかを見るため）。
 */
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { STARTUP_AUTO_RETRIES, STARTUP_RETRY_DELAY_MS } from './startup';

const core = vi.hoisted(() => ({
	initBanto: vi.fn(),
	connectEvents: vi.fn(),
	createHttpAuthProvider: vi.fn()
}));
// デモの模擬（`#lib/demo/index.js`）。本物は fetch・WebSocket を差し替えるので、ここでは呼ばれた
// 順と返す値だけを見る。
const demo = vi.hoisted(() => ({ startDemo: vi.fn() }));
const signIn = vi.hoisted(() => vi.fn());
vi.mock('#lib/demo/index.js', () => ({ startDemo: demo.startDemo }));
// #392 B2-2: サービスへ navigate した Tauri の窓で invoke を呼ばないことを見る。
const tauriCore = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauriCore.invoke }));
vi.mock('@banto/admin-core', async (importOriginal) => {
	const actual = await importOriginal<typeof import('@banto/admin-core')>();
	core.createHttpAuthProvider.mockImplementation(actual.createHttpAuthProvider);
	return {
		...actual,
		initBanto: core.initBanto,
		connectEvents: core.connectEvents,
		createHttpAuthProvider: core.createHttpAuthProvider
	};
});

const json = (status: number, body: unknown) =>
	new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

/** 自動再試行（`STARTUP_AUTO_RETRIES` 回、間隔 `STARTUP_RETRY_DELAY_MS`）を進める。 */
async function runAutoRetries(): Promise<void> {
	for (let i = 0; i < STARTUP_AUTO_RETRIES; i++) {
		await vi.advanceTimersByTimeAsync(STARTUP_RETRY_DELAY_MS);
	}
}

// 直近の `loadSetup()` の import。テストがタイムアウトして import が孤立しても、
// そのテストの afterEach で決着させる（fetch もタイマーもまだそのテストのもの。
// 次のテスト中に setup.ts が評価されて、次の fetch モックを叩くのを防ぐ）。
// hook の既定の時間制限（10 秒）では保留中の import を待ち切れないことがあるので、
// afterEach にも 60 秒の制限を明示する。
let pendingImport: Promise<unknown> | undefined;

async function loadSetup() {
	const imports = Promise.all([import('./setup'), import('./startupState.svelte')]);
	pendingImport = imports;
	const [setup, state] = await imports;
	let settled = false;
	// 失敗の経路（デモの模擬の初期化の失敗）の reject は各試験が見る。ここでは握りつぶす。
	void setup.bantoReady.then(
		() => {
			settled = true;
		},
		() => {}
	);
	return { setup, state, settled: () => settled };
}

// 先にモジュールグラフ（setup.ts → @banto/admin-core / @tauri-apps/api など）を
// 一度読み込んで変換結果をキャッシュしておく。各テストの `vi.resetModules()` +
// 再 import はこのキャッシュで速くなる。初回 import は負荷の高い Windows で 5 秒を
// 超えることがあり（#554 の検証 2026-10-10）、タイムアウトしたテストの import が
// 孤立したまま次のテスト中に `bantoReady` を走らせて、次の fetch モックを
// 叩く不具合を起こした。401 は Banto の応答で server になり、
// タイマーも再試行も使わない。
beforeAll(async () => {
	vi.stubGlobal('location', { origin: 'http://lan.test' });
	vi.stubGlobal(
		'fetch',
		vi.fn(async () => json(401, { kind: 'unauthorized' }))
	);
	try {
		const setup = await import('./setup');
		await import('./startupState.svelte');
		await setup.bantoReady;
	} finally {
		vi.unstubAllGlobals();
		core.initBanto.mockReset();
		core.connectEvents.mockReset();
	}
}, 60_000);

beforeEach(() => {
	vi.resetModules();
	vi.useFakeTimers();
	core.initBanto.mockReset();
	core.connectEvents.mockReset();
	core.createHttpAuthProvider.mockClear();
	demo.startDemo.mockReset();
	signIn.mockReset();
	vi.stubGlobal('location', { origin: 'http://lan.test' });
});

afterEach(async () => {
	await pendingImport?.catch(() => {});
	pendingImport = undefined;
	vi.clearAllTimers();
	vi.useRealTimers();
	vi.unstubAllGlobals();
	vi.unstubAllEnvs();
}, 60_000);

describe(
	'bantoReady: 一時的に届かないときは offline の模擬に落ちない（#286）',
	{ timeout: 30_000 },
	() => {
		const transient: [string, () => Promise<Response>][] = [
			[
				'fetch の例外（サーバーが止まっている）',
				async () => {
					throw new TypeError('fetch failed');
				}
			],
			['逆プロキシの HTML 503', async () => new Response('<html>', { status: 503 })],
			['Banto の本文を持たない 500', async () => json(500, { error: 'x' })]
		];

		for (const [label, failure] of transient) {
			it(`${label}: 起動待ちのまま「接続できません」になり、再接続で server になる`, async () => {
				let up = false;
				const fetchMock = vi.fn(async () => (up ? json(200, false) : failure()));
				vi.stubGlobal('fetch', fetchMock);

				const { setup, state, settled } = await loadSetup();
				await runAutoRetries();

				expect(fetchMock).toHaveBeenCalledTimes(STARTUP_AUTO_RETRIES + 1);
				expect(state.startupState.status).toBe('unreachable');
				expect(settled()).toBe(false);
				expect(core.initBanto).not.toHaveBeenCalled();

				// 利用者が「再接続」を押すまでは再試行しない（叩き続けない）。
				await vi.advanceTimersByTimeAsync(STARTUP_RETRY_DELAY_MS * 10);
				expect(fetchMock).toHaveBeenCalledTimes(STARTUP_AUTO_RETRIES + 1);

				up = true;
				state.retryStartup();
				await setup.bantoReady;

				expect(setup.getBantoMode()).toBe('server');
				expect(core.initBanto).toHaveBeenCalledTimes(1);
				expect(core.connectEvents).toHaveBeenCalledTimes(1);
			});
		}

		it('自動再試行のうちに届けば「接続できません」を出さずに server', async () => {
			let calls = 0;
			vi.stubGlobal(
				'fetch',
				vi.fn(async () => {
					calls += 1;
					if (calls === 1) throw new TypeError('fetch failed');
					return json(401, { kind: 'unauthorized' });
				})
			);

			const { setup, state } = await loadSetup();
			await runAutoRetries();
			await setup.bantoReady;

			expect(setup.getBantoMode()).toBe('server');
			expect(state.startupState.status).toBe('connecting');
		});
	}
);

describe('bantoReady: デモのビルド・静的ホスト', { timeout: 30_000 }, () => {
	it('VITE_BANTO_DEMO=1 のビルドは模擬を入れ終えてから、probe せずに server（メモリだけのトークンで login）', async () => {
		vi.stubEnv('VITE_BANTO_DEMO', '1');
		const fetchMock = vi.fn(async () => json(200, false));
		vi.stubGlobal('fetch', fetchMock);
		const order: string[] = [];
		demo.startDemo.mockImplementation(async () => {
			order.push('startDemo');
			return { signIn };
		});
		signIn.mockImplementation(async () => {
			order.push('login');
		});
		core.initBanto.mockImplementation(() => order.push('initBanto'));

		const { setup } = await loadSetup();
		await setup.bantoReady;

		expect(setup.getBantoMode()).toBe('server');
		expect(order).toEqual(['startDemo', 'login', 'initBanto']);
		expect(core.createHttpAuthProvider).toHaveBeenCalledWith({ storage: 'memory' });
		expect(signIn).toHaveBeenCalledTimes(1);
		// probe（`/api/auth/check`）もしない。
		expect(fetchMock).not.toHaveBeenCalled();
		expect(core.connectEvents).toHaveBeenCalledTimes(1);
	});

	it('VITE_BANTO_DEMO=1 で模擬の初期化が失敗したら、通常の provider を作らずに reject', async () => {
		vi.stubEnv('VITE_BANTO_DEMO', '1');
		const fetchMock = vi.fn(async () => json(200, false));
		vi.stubGlobal('fetch', fetchMock);
		demo.startDemo.mockRejectedValue(new Error('demo init failed'));

		const { setup } = await loadSetup();
		await expect(setup.bantoReady).rejects.toThrow('demo init failed');

		expect(core.createHttpAuthProvider).not.toHaveBeenCalled();
		expect(core.initBanto).not.toHaveBeenCalled();
		expect(core.connectEvents).not.toHaveBeenCalled();
		expect(fetchMock).not.toHaveBeenCalled();
		expect(setup.isBantoReady()).toBe(false);
	});

	it('VITE_BANTO_DEMO=1 で login が失敗したら、initBanto に進まずに reject', async () => {
		vi.stubEnv('VITE_BANTO_DEMO', '1');
		vi.stubGlobal(
			'fetch',
			vi.fn(async () => json(200, false))
		);
		demo.startDemo.mockResolvedValue({ signIn });
		signIn.mockRejectedValue(new Error('demo login failed'));

		const { setup } = await loadSetup();
		await expect(setup.bantoReady).rejects.toThrow('demo login failed');

		expect(core.initBanto).not.toHaveBeenCalled();
		expect(core.connectEvents).not.toHaveBeenCalled();
		expect(setup.isBantoReady()).toBe(false);
	});

	it('静的ホストの 404 も届かない扱い: initBanto を呼ばず「接続できません」', async () => {
		vi.stubGlobal(
			'fetch',
			vi.fn(async () => new Response('<html>', { status: 404 }))
		);

		const { state, settled } = await loadSetup();
		await runAutoRetries();

		expect(state.startupState.status).toBe('unreachable');
		expect(settled()).toBe(false);
		expect(core.initBanto).not.toHaveBeenCalled();
		expect(core.connectEvents).not.toHaveBeenCalled();
	});

	it('VITE_BANTO_DEMO が 1 以外なら demo ビルドとは扱わない（server が答えれば server）', async () => {
		vi.stubEnv('VITE_BANTO_DEMO', '0');
		vi.stubGlobal(
			'fetch',
			vi.fn(async () => json(200, false))
		);

		const { setup } = await loadSetup();
		await setup.bantoReady;

		expect(setup.getBantoMode()).toBe('server');
	});
});

describe('bantoReady: Tauri の内部オブジェクトがある窓（#392 B2-2）', { timeout: 30_000 }, () => {
	it('origin がサービス（http://127.0.0.1:<port>）なら probe して server（invoke しない）', async () => {
		vi.stubGlobal('location', { origin: 'http://127.0.0.1:8721' });
		vi.stubGlobal('window', {
			__TAURI_INTERNALS__: {},
			location: { origin: 'http://127.0.0.1:8721' }
		});
		const fetchMock = vi.fn(async () => json(401, { kind: 'unauthorized' }));
		vi.stubGlobal('fetch', fetchMock);

		const { setup } = await loadSetup();
		await setup.bantoReady;

		expect(setup.isTauri()).toBe(false);
		expect(setup.getBantoMode()).toBe('server');
		expect(fetchMock).toHaveBeenCalledWith(
			'http://127.0.0.1:8721/api/auth/check',
			expect.anything()
		);
		expect(core.connectEvents).toHaveBeenCalledTimes(1);
		expect(tauriCore.invoke).not.toHaveBeenCalled();
	});

	it('origin が Tauri 自身（http://tauri.localhost）なら probe せずに tauri', async () => {
		vi.stubGlobal('window', {
			__TAURI_INTERNALS__: {},
			location: { origin: 'http://tauri.localhost' }
		});
		const fetchMock = vi.fn(async () => json(200, false));
		vi.stubGlobal('fetch', fetchMock);

		const { setup } = await loadSetup();
		await setup.bantoReady;

		expect(setup.getBantoMode()).toBe('tauri');
		expect(fetchMock).not.toHaveBeenCalled();
	});
});
