/**
 * #1210: 運転バーと状態画面が共有する store（`runControl.svelte.ts`）。
 * 古い応答を捨てる・取得失敗で古い状態を残さない・二重操作を防ぐ・確認を断ったら API を
 * 呼ばない・権限とローカルシェルの条件、進行イベントの listen が 1 つで後片付けされること。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const sessionMock = vi.hoisted(() => ({ role: 'admin', generation: 1 }));
vi.mock('#lib/session.svelte.js', () => ({ sessionStore: sessionMock }));
vi.mock('#lib/toast.svelte.js', () => ({ toastStore: { push: vi.fn() } }));
vi.mock('./hubStatus', () => ({ getHubStatus: vi.fn() }));
vi.mock('./tagRegistryAdmin', () => ({
	listPlcConnections: vi.fn(),
	isVirtualConnection: () => false
}));
vi.mock('./collectionControlAdmin', () => ({
	startCollection: vi.fn(),
	startAllSimulationCollection: vi.fn(),
	stopCollection: vi.fn()
}));
vi.mock('./hostSwitchShell', async () => {
	const actual = await vi.importActual<typeof import('./hostSwitchShell')>('./hostSwitchShell');
	return {
		...actual,
		isLocalShell: () => false,
		getHostSwitchStatus: vi.fn(),
		listenHostSwitchProgress: vi.fn(),
		switchToService: vi.fn(),
		switchToDesktop: vi.fn(),
		restoreSettingMode: vi.fn()
	};
});

import { toastStore } from '#lib/toast.svelte.js';
import { getHubStatus, type StatusResponse } from './hubStatus';
import { listPlcConnections } from './tagRegistryAdmin';
import {
	startAllSimulationCollection,
	startCollection,
	stopCollection
} from './collectionControlAdmin';
import {
	getHostSwitchStatus,
	listenHostSwitchProgress,
	switchToDesktop,
	switchToService,
	type HostSwitchProgress,
	type HostSwitchStatus
} from './hostSwitchShell';
import { RunControlStore } from './runControl.svelte';
import {
	SERVICE_START_CONFIRM_TEXT,
	SERVICE_STOP_CONFIRM_TEXT,
	statusFailureToast
} from './runControlView';

function status(state: string, extra: Partial<StatusResponse> = {}): StatusResponse {
	return {
		revision: 1,
		last_config_error: null,
		collection_state: state,
		collection_mode: 'configured',
		last_runtime_error: null,
		write_enabled: false,
		...extra
	} as unknown as StatusResponse;
}

function deferred<T>() {
	let resolve!: (v: T) => void;
	let reject!: (e: unknown) => void;
	const promise = new Promise<T>((res, rej) => {
		resolve = res;
		reject = rej;
	});
	return { promise, resolve, reject };
}

const host = (over: Partial<HostSwitchStatus> = {}): HostSwitchStatus => ({
	scmState: 'Stopped',
	autoStart: false,
	canOperate: true,
	view: 'desktop',
	switching: false,
	...over
});

let confirmSpy: ReturnType<typeof vi.fn>;

beforeEach(() => {
	sessionMock.role = 'admin';
	sessionMock.generation = 1;
	vi.mocked(getHubStatus).mockReset();
	vi.mocked(listPlcConnections).mockReset().mockResolvedValue([]);
	vi.mocked(startCollection)
		.mockReset()
		.mockResolvedValue({} as never);
	vi.mocked(stopCollection)
		.mockReset()
		.mockResolvedValue({} as never);
	vi.mocked(switchToService).mockReset().mockResolvedValue();
	vi.mocked(switchToDesktop).mockReset().mockResolvedValue();
	vi.mocked(getHostSwitchStatus).mockReset().mockResolvedValue(host());
	vi.mocked(listenHostSwitchProgress).mockReset();
	vi.mocked(toastStore.push).mockReset();
	confirmSpy = vi.fn(() => true);
	vi.stubGlobal('window', { confirm: confirmSpy });
});

afterEach(() => {
	vi.unstubAllGlobals();
	vi.useRealTimers();
});

describe('取得', () => {
	it('古い応答が新しい状態を上書きしない', async () => {
		const store = new RunControlStore();
		const slow = deferred<StatusResponse>();
		vi.mocked(getHubStatus).mockReturnValueOnce(slow.promise);
		const first = store.refresh();
		vi.mocked(getHubStatus).mockResolvedValueOnce(status('running'));
		await store.refresh();
		expect(store.status?.collection_state).toBe('running');
		slow.resolve(status('stopped'));
		await first;
		expect(store.status?.collection_state).toBe('running');
	});

	it('取得に失敗したら statusFailed を立て、次の成功で戻る', async () => {
		const store = new RunControlStore();
		vi.mocked(getHubStatus).mockResolvedValueOnce(status('running'));
		await store.refresh();
		expect(store.statusFailed).toBe(false);
		vi.mocked(getHubStatus).mockRejectedValueOnce(new Error('down'));
		expect(await store.refresh()).toBe(false);
		expect(store.statusFailed).toBe(true);
		expect(store.statusFailureSeq).toBe(1);
		vi.mocked(getHubStatus).mockResolvedValueOnce(status('stopped'));
		expect(await store.refresh()).toBe(true);
		expect(store.statusFailed).toBe(false);
		expect(store.status?.collection_state).toBe('stopped');
	});

	it('acquire は 3 秒ごとに取り、最後の release で止まる。取得は重ならない', async () => {
		vi.useFakeTimers();
		const store = new RunControlStore();
		const gate = deferred<StatusResponse>();
		vi.mocked(getHubStatus).mockReturnValueOnce(gate.promise);
		const release = store.acquire();
		const release2 = store.acquire();
		await vi.advanceTimersByTimeAsync(9000);
		expect(getHubStatus).toHaveBeenCalledTimes(1); // 1 回目が決着するまで次を予約しない
		vi.mocked(getHubStatus).mockResolvedValue(status('running'));
		gate.resolve(status('running'));
		await vi.advanceTimersByTimeAsync(3000);
		expect(getHubStatus).toHaveBeenCalledTimes(2);
		release();
		await vi.advanceTimersByTimeAsync(3000);
		expect(getHubStatus).toHaveBeenCalledTimes(3); // まだ 1 人いる
		release2();
		await vi.advanceTimersByTimeAsync(30000);
		expect(getHubStatus).toHaveBeenCalledTimes(3);
	});
});

describe('収集の操作', () => {
	it('確認を断ったら開始 API を呼ばず、busy は戻る', async () => {
		const store = new RunControlStore();
		vi.mocked(getHubStatus).mockResolvedValue(status('stopped'));
		await store.refresh();
		confirmSpy.mockReturnValueOnce(false);
		await store.startCollectionWithConfirm();
		expect(startCollection).not.toHaveBeenCalled();
		expect(store.collectionBusy).toBe(false);
	});

	it('確認文は件数を含み、承認すると開始して取り直す', async () => {
		const store = new RunControlStore();
		vi.mocked(getHubStatus).mockResolvedValue(status('stopped'));
		await store.refresh();
		await store.startCollectionWithConfirm();
		expect(String(confirmSpy.mock.calls[0]?.[0])).toContain('設定どおり収集を開始しますか。');
		expect(startCollection).toHaveBeenCalledTimes(1);
		expect(toastStore.push).toHaveBeenCalledWith('success', '収集を開始しました');
	});

	it('操作中の二重呼び出し（ヘッダーと状態画面の同時操作）は 2 回目を無視する', async () => {
		const store = new RunControlStore();
		vi.mocked(getHubStatus).mockResolvedValue(status('stopped'));
		await store.refresh();
		const gate = deferred<never[]>();
		vi.mocked(listPlcConnections).mockReturnValueOnce(gate.promise as never);
		const a = store.startCollectionWithConfirm();
		expect(store.collectionBusy).toBe(true);
		await store.startCollectionWithConfirm();
		await store.stopCollectionWithConfirm();
		expect(listPlcConnections).toHaveBeenCalledTimes(1);
		expect(confirmSpy).not.toHaveBeenCalled();
		gate.resolve([]);
		await a;
		expect(startCollection).toHaveBeenCalledTimes(1);
	});

	describe('接続一覧を待つ間に押した人が変わったら、確認も開始要求も出さない', () => {
		async function pending() {
			const store = new RunControlStore();
			vi.mocked(getHubStatus).mockResolvedValue(status('stopped'));
			await store.refresh();
			const gate = deferred<never[]>();
			vi.mocked(listPlcConnections).mockReturnValueOnce(gate.promise as never);
			const op = store.startCollectionWithConfirm();
			return { store, gate, op };
		}

		it('(a) 寿命が変わった（release / acquire）', async () => {
			vi.mocked(listenHostSwitchProgress).mockResolvedValue(vi.fn());
			const { store, gate, op } = await pending();
			const release = store.acquire();
			release();
			store.acquire();
			gate.resolve([]);
			await op;
			expect(confirmSpy).not.toHaveBeenCalled();
			expect(startCollection).not.toHaveBeenCalled();
			expect(store.collectionBusy).toBe(false);
		});

		it('(a2) release しただけ（次の acquire がまだ）でも中止', async () => {
			const { store, gate, op } = await pending();
			store.acquire()();
			gate.resolve([]);
			await op;
			expect(confirmSpy).not.toHaveBeenCalled();
			expect(startCollection).not.toHaveBeenCalled();
		});

		it('(b) 寿命は同じでセッションだけ変わった（別の管理者がログイン）', async () => {
			const { store, gate, op } = await pending();
			sessionMock.generation = 2;
			gate.resolve([]);
			await op;
			expect(confirmSpy).not.toHaveBeenCalled();
			expect(startCollection).not.toHaveBeenCalled();
			expect(store.collectionBusy).toBe(false);
		});

		it('(b2) 管理者でなくなった', async () => {
			const { gate, op } = await pending();
			sessionMock.role = 'viewer';
			gate.resolve([]);
			await op;
			expect(confirmSpy).not.toHaveBeenCalled();
			expect(startCollection).not.toHaveBeenCalled();
		});

		it('(c) 確認の最中にセッションが変わったら、承認されても POST しない', async () => {
			const { gate, op } = await pending();
			confirmSpy.mockImplementationOnce(() => {
				sessionMock.generation = 2;
				return true;
			});
			gate.resolve([]);
			await op;
			expect(confirmSpy).toHaveBeenCalledTimes(1);
			expect(startCollection).not.toHaveBeenCalled();
		});

		it('(d) 一覧の取得の失敗は、変わっていたらトーストを出さない', async () => {
			const { gate, op } = await pending();
			sessionMock.generation = 2;
			gate.reject(new Error('down'));
			await op;
			expect(toastStore.push).not.toHaveBeenCalled();
		});

		it('変わらなければ今までどおり確認して送る', async () => {
			const { gate, op } = await pending();
			gate.resolve([]);
			await op;
			expect(confirmSpy).toHaveBeenCalledTimes(1);
			expect(startCollection).toHaveBeenCalledTimes(1);
		});
	});

	it('失敗は toast に出して busy を戻す', async () => {
		const store = new RunControlStore();
		vi.mocked(getHubStatus).mockResolvedValue(status('running'));
		await store.refresh();
		vi.mocked(stopCollection).mockRejectedValueOnce(new Error('nope'));
		await store.stopCollectionWithConfirm();
		expect(toastStore.push).toHaveBeenCalledWith('error', expect.stringContaining('nope'));
		expect(store.collectionBusy).toBe(false);
	});
});

describe('収集の操作と寿命（決着しない要求のままログアウト・再ログイン）', () => {
	type Kind = 'start' | 'startAll' | 'stop';
	const kinds: Kind[] = ['start', 'startAll', 'stop'];

	function api(kind: Kind) {
		return kind === 'start'
			? vi.mocked(listPlcConnections)
			: kind === 'startAll'
				? vi.mocked(startAllSimulationCollection)
				: vi.mocked(stopCollection);
	}
	function run(store: RunControlStore, kind: Kind): Promise<void> {
		return kind === 'start'
			? store.startCollectionWithConfirm()
			: kind === 'startAll'
				? store.startAllSimulationWithConfirm()
				: store.stopCollectionWithConfirm();
	}
	async function ready(): Promise<RunControlStore> {
		vi.mocked(listenHostSwitchProgress).mockResolvedValue(vi.fn());
		vi.mocked(startAllSimulationCollection)
			.mockReset()
			.mockResolvedValue({} as never);
		vi.mocked(getHubStatus).mockResolvedValue(status('stopped'));
		const store = new RunControlStore();
		await store.refresh();
		return store;
	}
	/** 最初の操作を保留にしてから release → acquire（ログアウト → 再ログイン相当）する。 */
	async function relogin(store: RunControlStore, kind: Kind) {
		const gate = deferred<never>();
		api(kind).mockReturnValueOnce(gate.promise as never);
		const old = run(store, kind);
		expect(store.collectionBusy).toBe(true);
		store.acquire()();
		const release = store.acquire();
		sessionMock.generation = 2;
		return { gate, old, release };
	}

	for (const kind of kinds) {
		describe(kind, () => {
			it('決着しない要求のまま release → acquire したら busy が下り、次の操作を始められる', async () => {
				const store = await ready();
				await relogin(store, kind);
				expect(store.collectionBusy).toBe(false);
				api(kind)
					.mockReset()
					.mockResolvedValue((kind === 'start' ? [] : {}) as never);
				const before = confirmSpy.mock.calls.length;
				await run(store, kind);
				expect(confirmSpy).toHaveBeenCalledTimes(before + 1);
				expect(store.collectionBusy).toBe(false);
			});

			for (const outcome of ['resolve', 'reject'] as const) {
				it(`次の操作の最中に古い要求が${outcome === 'resolve' ? '成功' : '失敗'}しても、新しい busy を下ろさず、トーストも出さない`, async () => {
					const store = await ready();
					const { gate, old } = await relogin(store, kind);
					const next = deferred<never>();
					api(kind).mockReturnValueOnce(next.promise as never);
					const second = run(store, kind);
					expect(store.collectionBusy).toBe(true);
					const refreshes = vi.mocked(getHubStatus).mock.calls.length;
					if (outcome === 'resolve') gate.resolve((kind === 'start' ? [] : {}) as never);
					else gate.reject(new Error('stale'));
					await old;
					expect(store.collectionBusy).toBe(true);
					expect(toastStore.push).not.toHaveBeenCalled();
					expect(vi.mocked(getHubStatus).mock.calls.length).toBe(refreshes);
					next.resolve((kind === 'start' ? [] : {}) as never);
					await second;
					expect(store.collectionBusy).toBe(false);
				});
			}
		});
	}
});

describe('サービス切替', () => {
	async function localStore(over: Partial<HostSwitchStatus> = {}): Promise<RunControlStore> {
		const store = new RunControlStore();
		store.localShell = true;
		vi.mocked(getHubStatus).mockResolvedValue(status('stopped'));
		vi.mocked(getHostSwitchStatus).mockResolvedValue(host(over));
		await store.refresh();
		await store.refreshHostSwitch();
		return store;
	}

	it('ローカルシェルでなければ切り替えられない（遠隔のブラウザ）', async () => {
		const store = new RunControlStore();
		vi.mocked(getHubStatus).mockResolvedValue(status('stopped'));
		await store.refresh();
		expect(store.allowSwitchToService).toBe(false);
		expect(store.allowSwitchToDesktop).toBe(false);
	});

	it('管理者でなければ切り替えられない', async () => {
		const store = await localStore();
		expect(store.allowSwitchToService).toBe(true);
		sessionMock.role = 'viewer';
		expect(store.allowSwitchToService).toBe(false);
	});

	it('確認を断ったらシェルを呼ばない', async () => {
		const store = await localStore();
		confirmSpy.mockReturnValueOnce(false);
		await store.switchToService(SERVICE_START_CONFIRM_TEXT);
		expect(switchToService).not.toHaveBeenCalled();
		expect(store.hostSwitchBusy).toBe(false);
	});

	it('承認すると busy になり、進行中は二重に始められず、done で戻る', async () => {
		const store = await localStore();
		await store.switchToService(SERVICE_START_CONFIRM_TEXT);
		expect(confirmSpy).toHaveBeenCalledWith(SERVICE_START_CONFIRM_TEXT);
		expect(switchToService).toHaveBeenCalledTimes(1);
		expect(store.hostSwitchBusy).toBe(true);
		expect(store.allowSwitchToService).toBe(false);
		expect(store.collectionDisabled).toBe(true);
		await store.switchToService(SERVICE_START_CONFIRM_TEXT);
		await store.startCollectionWithConfirm();
		expect(switchToService).toHaveBeenCalledTimes(1);
		expect(startCollection).not.toHaveBeenCalled();
	});

	it('view が service のときだけ「設定モードへ戻す」が通る', async () => {
		const store = await localStore({ view: 'service' });
		expect(store.allowSwitchToService).toBe(false);
		expect(store.allowSwitchToDesktop).toBe(true);
		await store.switchToDesktop(SERVICE_STOP_CONFIRM_TEXT);
		expect(switchToDesktop).toHaveBeenCalledTimes(1);
	});

	it('シェルが失敗したら busy を戻して toast', async () => {
		const store = await localStore();
		vi.mocked(switchToService).mockRejectedValueOnce('拒否された');
		await store.switchToService(null);
		expect(store.hostSwitchBusy).toBe(false);
		expect(store.hostSwitchError).toBe('拒否された');
		expect(toastStore.push).toHaveBeenCalledWith('error', '拒否された');
	});

	it('進行イベントの listen は 1 つで、最後の release で外す。done で busy が戻る', async () => {
		vi.useFakeTimers();
		const unlisten = vi.fn();
		let emit: (ev: HostSwitchProgress) => void = () => {};
		vi.mocked(listenHostSwitchProgress).mockImplementation(async (cb) => {
			emit = cb;
			return unlisten;
		});
		vi.mocked(getHubStatus).mockResolvedValue(status('stopped'));
		vi.mocked(getHostSwitchStatus).mockResolvedValue(host());
		const store = new RunControlStore();
		store.localShell = true;
		const r1 = store.acquire();
		const r2 = store.acquire();
		await vi.advanceTimersByTimeAsync(0);
		expect(listenHostSwitchProgress).toHaveBeenCalledTimes(1);
		emit({ phase: 'x', message: '切替中', done: false, error: null });
		expect(store.hostSwitchBusy).toBe(true);
		emit({ phase: 'x', message: '終わり', done: true, error: null });
		expect(store.hostSwitchBusy).toBe(false);
		r1();
		expect(unlisten).not.toHaveBeenCalled();
		r2();
		expect(unlisten).toHaveBeenCalledTimes(1);
	});
});

describe('失敗のトースト（状態画面）', () => {
	it('回復した後は、過去の失敗の回数があっても出さない', () => {
		expect(statusFailureToast(0, { failed: false, seq: 3, error: null })).toBeNull();
		expect(statusFailureToast(3, { failed: false, seq: 3, error: null })).toBeNull();
	});
	it('失敗中で回数が増えたときだけ出す', () => {
		expect(statusFailureToast(0, { failed: true, seq: 1, error: 'down' })).toBe('down');
		expect(statusFailureToast(1, { failed: true, seq: 1, error: 'down' })).toBeNull();
		expect(statusFailureToast(1, { failed: true, seq: 2, error: null })).toBe(
			'状態を取得できません'
		);
	});
});

describe('復旧の道と寿命', () => {
	async function localStore(over: Partial<HostSwitchStatus> = {}): Promise<RunControlStore> {
		const store = new RunControlStore();
		store.localShell = true;
		vi.mocked(getHubStatus).mockResolvedValue(status('stopped'));
		vi.mocked(getHostSwitchStatus).mockResolvedValue(host(over));
		await store.refresh();
		await store.refreshHostSwitch();
		return store;
	}

	it('Hub の状態が取れなくても、サービスから設定モードへ戻せる', async () => {
		const store = await localStore({ view: 'service' });
		vi.mocked(getHubStatus).mockRejectedValueOnce(new Error('down'));
		await store.refresh();
		expect(store.statusFailed).toBe(true);
		expect(store.allowSwitchToDesktop).toBe(true);
	});

	it('取得を借り直すと、前の寿命の busy・進行・状態を持ち越さない', async () => {
		vi.useFakeTimers();
		vi.mocked(listenHostSwitchProgress).mockResolvedValue(vi.fn());
		vi.mocked(getHubStatus).mockResolvedValue(status('running'));
		vi.mocked(getHostSwitchStatus).mockResolvedValue(host());
		const store = new RunControlStore();
		store.localShell = true;
		const release = store.acquire();
		await vi.advanceTimersByTimeAsync(0);
		store.hostSwitchBusy = true;
		store.hostProgress = { phase: 'x', message: 'm', done: false, error: null };
		store.hostSwitchError = 'e';
		store.hostFallbackCause = 'c';
		expect(store.status?.collection_state).toBe('running');
		release();
		vi.mocked(getHubStatus).mockReturnValue(new Promise(() => {}));
		store.acquire();
		expect(store.hostSwitchBusy).toBe(false);
		expect(store.hostProgress).toBeNull();
		expect(store.hostSwitchError).toBeNull();
		expect(store.hostFallbackCause).toBeNull();
		expect(store.status).toBeNull();
		expect(store.statusSettled).toBe(false);
		expect(store.statusFailureSeq).toBe(0);
	});

	it('止めた後に決着した古い取得・host の応答は適用しない', async () => {
		vi.useFakeTimers();
		vi.mocked(listenHostSwitchProgress).mockResolvedValue(vi.fn());
		const slow = deferred<StatusResponse>();
		const slowHost = deferred<HostSwitchStatus>();
		vi.mocked(getHubStatus).mockReturnValue(slow.promise);
		vi.mocked(getHostSwitchStatus).mockReturnValue(slowHost.promise);
		const store = new RunControlStore();
		store.localShell = true;
		const release = store.acquire();
		const pending = store.refresh();
		const pendingHost = store.refreshHostSwitch();
		release();
		slow.resolve(status('running'));
		slowHost.resolve(host({ view: 'service' }));
		await pending;
		await pendingHost;
		expect(store.status).toBeNull();
		expect(store.hostSwitch).toBeNull();
	});

	it('寿命をまたいだ切替の失敗は、新しい寿命の busy を下ろさない', async () => {
		vi.useFakeTimers();
		vi.mocked(listenHostSwitchProgress).mockResolvedValue(vi.fn());
		vi.mocked(getHubStatus).mockResolvedValue(status('stopped'));
		vi.mocked(getHostSwitchStatus).mockResolvedValue(host());
		const store = new RunControlStore();
		store.localShell = true;
		const release = store.acquire();
		await vi.advanceTimersByTimeAsync(0);
		const failing = deferred<void>();
		vi.mocked(switchToService).mockReturnValueOnce(failing.promise);
		const op = store.switchToService(null);
		release();
		store.acquire();
		store.hostSwitchBusy = true; // 新しい寿命で別の切替が進行中
		failing.reject('古い失敗');
		await op;
		expect(store.hostSwitchBusy).toBe(true);
		expect(store.hostSwitchError).toBeNull();
	});
});
