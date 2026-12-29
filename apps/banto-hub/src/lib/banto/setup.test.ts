/**
 * `setup.ts` の `bantoReady` のデモの分岐（GitHub Pages のデモ、docs/demo-pages-design.md
 * §3.1・§3.2）の確認:
 *
 * - `VITE_BANTO_DEMO=1` のビルドは、模擬（`#lib/demo/`）を入れ終えてから通常の provider を
 *   作る。トークンはメモリだけ（`storage: 'memory'`、banto#838）で、模擬の login で得てから
 *   `initBanto` へ進む。loopback の掃除（`purgeLoopbackRememberedToken`）は呼ばない。
 * - 模擬の初期化が失敗したら、通常の provider を作らずに reject する。
 * - フラグの無いビルドは今までどおり（掃除の後に既定のキーで作る。模擬は読み込まない）。
 *
 * provider の配線そのものではなく、呼ぶ順と引数を見るため、`initBanto`・`connectEvents`・
 * `createHttpAuthProvider` と掃除・模擬を差し替える。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const core = vi.hoisted(() => ({
	initBanto: vi.fn(),
	connectEvents: vi.fn(),
	createHttpAuthProvider: vi.fn(),
	createPanelSessionAuthProvider: vi.fn(),
	sharePanelSession: vi.fn(),
	getSessionController: vi.fn()
}));
const purge = vi.hoisted(() => ({ purgeLoopbackRememberedToken: vi.fn() }));
const demo = vi.hoisted(() => ({ startDemo: vi.fn() }));
const signIn = vi.hoisted(() => vi.fn());

vi.mock('@banto/admin-core', async (importOriginal) => ({
	...(await importOriginal<typeof import('@banto/admin-core')>()),
	initBanto: core.initBanto,
	connectEvents: core.connectEvents,
	createHttpAuthProvider: core.createHttpAuthProvider,
	createPanelSessionAuthProvider: core.createPanelSessionAuthProvider,
	sharePanelSession: core.sharePanelSession,
	getSessionController: core.getSessionController
}));
vi.mock('./loopbackTokenPurge', () => purge);
vi.mock('#lib/demo/index.js', () => demo);

// 試験ごとに `setup.ts` とその先を全部読み込み直すので、PC が混んでいると既定の 5 秒を超える。
vi.setConfig({ testTimeout: 30_000 });

async function loadSetup() {
	const setup = await import('./setup');
	// 失敗の経路の reject は各試験が見る。
	void setup.bantoReady.catch(() => {});
	return setup;
}

beforeEach(() => {
	vi.resetModules();
	core.initBanto.mockReset();
	core.connectEvents.mockReset();
	core.createHttpAuthProvider.mockReset();
	core.createHttpAuthProvider.mockImplementation(() => ({ getToken: () => null }));
	core.createPanelSessionAuthProvider.mockReset();
	core.createPanelSessionAuthProvider.mockImplementation(() => ({ getToken: () => null }));
	core.sharePanelSession.mockReset();
	core.getSessionController.mockReset();
	signIn.mockReset();
	purge.purgeLoopbackRememberedToken.mockReset();
	purge.purgeLoopbackRememberedToken.mockResolvedValue(undefined);
	demo.startDemo.mockReset();
});

afterEach(() => {
	vi.unstubAllEnvs();
	vi.unstubAllGlobals();
});

describe('bantoReady: デモのビルド', () => {
	it('模擬を入れ終えてから、メモリだけの provider を作って login し、initBanto へ進む（掃除はしない）', async () => {
		vi.stubEnv('VITE_BANTO_DEMO', '1');
		const order: string[] = [];
		const auth = { getToken: () => null };
		demo.startDemo.mockImplementation(async () => {
			order.push('startDemo');
			return { signIn };
		});
		signIn.mockImplementation(async () => {
			order.push('login');
		});
		core.createHttpAuthProvider.mockImplementation(() => {
			order.push('createHttpAuthProvider');
			return auth;
		});
		core.initBanto.mockImplementation(() => order.push('initBanto'));

		const setup = await loadSetup();
		await setup.bantoReady;

		expect(order).toEqual(['startDemo', 'createHttpAuthProvider', 'login', 'initBanto']);
		expect(core.createHttpAuthProvider).toHaveBeenCalledWith({ storage: 'memory' });
		expect(signIn).toHaveBeenCalledWith(auth);
		expect(core.connectEvents).toHaveBeenCalledTimes(1);
		expect(purge.purgeLoopbackRememberedToken).not.toHaveBeenCalled();
	});

	it('模擬の初期化が失敗したら、通常の provider を作らずに reject', async () => {
		vi.stubEnv('VITE_BANTO_DEMO', '1');
		demo.startDemo.mockRejectedValue(new Error('demo init failed'));

		const setup = await loadSetup();
		await expect(setup.bantoReady).rejects.toThrow('demo init failed');

		expect(core.createHttpAuthProvider).not.toHaveBeenCalled();
		expect(core.initBanto).not.toHaveBeenCalled();
		expect(core.connectEvents).not.toHaveBeenCalled();
		expect(purge.purgeLoopbackRememberedToken).not.toHaveBeenCalled();
	});
});

describe('bantoReady: デモのログインの失敗', () => {
	it('login が失敗したら、initBanto・connectEvents に進まずに reject', async () => {
		vi.stubEnv('VITE_BANTO_DEMO', '1');
		demo.startDemo.mockResolvedValue({ signIn });
		signIn.mockRejectedValue(new Error('demo login failed'));

		const setup = await loadSetup();
		await expect(setup.bantoReady).rejects.toThrow('demo login failed');

		expect(core.initBanto).not.toHaveBeenCalled();
		expect(core.connectEvents).not.toHaveBeenCalled();
	});
});

describe('bantoReady: フラグの無いビルド', () => {
	it('掃除の後に既定のキーで作り、模擬は読み込まない', async () => {
		const setup = await loadSetup();
		await setup.bantoReady;

		expect(purge.purgeLoopbackRememberedToken).toHaveBeenCalledTimes(1);
		expect(core.createHttpAuthProvider).toHaveBeenCalledWith({});
		expect(demo.startDemo).not.toHaveBeenCalled();
		expect(core.initBanto).toHaveBeenCalledTimes(1);
	});
});

describe('bantoReady: 見張りの窓へのセッションの引き継ぎ（#1281 PR2、tyaro/banto#1128）', () => {
	const TICKET = '0123456789abcdef0123456789abcdef';

	it('パネルの窓は切符でセッションを受け取る provider を作り、掃除も共有もしない', async () => {
		vi.stubGlobal('location', { pathname: '/panel/watch', hash: `#panel-session=${TICKET}` });
		const setup = await loadSetup();
		await setup.bantoReady;
		expect(core.createPanelSessionAuthProvider).toHaveBeenCalledWith({
			panelId: 'watch',
			ticket: TICKET
		});
		expect(core.createHttpAuthProvider).not.toHaveBeenCalled();
		expect(purge.purgeLoopbackRememberedToken).not.toHaveBeenCalled();
		expect(core.sharePanelSession).not.toHaveBeenCalled();
		expect(setup.getPanelSessionShare()).toBeUndefined();
	});

	it('切符の無いパネルの窓は ticket: null（誰にも尋ねない＝ログインが必要）', async () => {
		vi.stubGlobal('location', { pathname: '/panel/watch', hash: '' });
		const setup = await loadSetup();
		await setup.bantoReady;
		expect(core.createPanelSessionAuthProvider).toHaveBeenCalledWith({
			panelId: 'watch',
			ticket: null
		});
	});

	it('シェルのメインの窓だけが共有を作り、切符を sessionStorage に覚える', async () => {
		vi.stubGlobal('location', { pathname: '/tags', hash: '' });
		vi.stubGlobal('window', { __TAURI_INTERNALS__: {} });
		const auth = { getToken: () => 'tok' };
		const controller = { subscribe: () => () => {} };
		const share = { admit: vi.fn(), revoke: vi.fn(), stop: vi.fn() };
		core.createHttpAuthProvider.mockImplementation(() => auth);
		core.getSessionController.mockReturnValue(controller);
		core.sharePanelSession.mockReturnValue(share);
		const setup = await loadSetup();
		await setup.bantoReady;
		expect(core.sharePanelSession).toHaveBeenCalledTimes(1);
		const options = core.sharePanelSession.mock.calls[0][0];
		expect(options.authProvider).toBe(auth);
		expect(options.sessionController).toBe(controller);
		expect(options.ticketStorage).toBeDefined();
		expect(setup.getPanelSessionShare()).toBe(share);
	});

	it('ブラウザのメインの窓（シェルでない）は共有を作らない', async () => {
		vi.stubGlobal('location', { pathname: '/tags', hash: '' });
		const setup = await loadSetup();
		await setup.bantoReady;
		expect(core.sharePanelSession).not.toHaveBeenCalled();
		expect(setup.getPanelSessionShare()).toBeUndefined();
	});
});
