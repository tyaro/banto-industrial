/**
 * `connectTagStream` の再接続の扱いのユニットテスト（#441）。
 *
 * 守りたいこと:
 * - close `1008` を受けたら**再接続しない**（新しい `WebSocket` を作らない）。
 *   `session_revoked` は `onHalt` に
 *   `recheckSession`、`api_key_*`・未知の理由文は `halt` を渡す。
 * - 通常の切断（`1006`・`1000`・`1013`）は従来どおり再接続する。
 * - 止まった購読は `resume()` で戻る（回復導線）。`disconnect()` の後の
 *   `resume()` は何もしない。
 * - #445: 再接続が続けて失敗したら（切れている間の失効はブラウザには `1006`
 *   にしか見えない）、`probeSession` を 1 回だけ呼ぶ。`session` なら再接続を
 *   続けて数え直す、`login` なら再接続をやめて `onHalt` の `recheckSession`
 *   へ合流する、`unverified` ならバックオフを守って続ける。
 * - #447 のレビュー: 再接続の最中にトークンが消えたら `token_cleared` で確認へ
 *   進む（最初の未ログインの待ちとは区別）。確認の最中の失敗を確認の前の結果で
 *   打ち消さない。
 *
 * ブラウザの `WebSocket` は偽物に差し替える。`@banto/admin-core` のパッケージ入口は
 * この最小 vitest 構成では読めない（`localAdmin.test.ts` の doc comment 参照）ので、使う部分だけ
 * 差し替える。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const auth = vi.hoisted(() => ({ token: 'tok-1' as string | null }));

vi.mock('./setup', () => ({ CSRF_HEADER: { 'X-Banto-Client': 'banto' } }));
vi.mock('@banto/admin-core', () => ({
	getAuthProvider: () => ({ getToken: () => auth.token }),
	ProviderError: class extends Error {}
}));

import { connectTagStream } from './tagMonitorAdmin';
import { replaceOrMergeTagValues, type RowValue } from './monitorValues';
import type { SessionProbeResult } from './streamClose';
import {
	cellDisplayMode,
	initialStreamView,
	monitorCellDisplay,
	streamStatusLine,
	streamViewReducer,
	type StreamHalt,
	type StreamViewEvent
} from './monitorStreamView';

class FakeWebSocket {
	static readonly CONNECTING = 0;
	static readonly OPEN = 1;
	static readonly CLOSING = 2;
	static readonly CLOSED = 3;
	static instances: FakeWebSocket[] = [];

	readyState = FakeWebSocket.CONNECTING;
	onopen: (() => void) | null = null;
	onmessage: ((ev: { data: unknown }) => void) | null = null;
	onclose: ((ev: { code: number; reason: string }) => void) | null = null;
	onerror: (() => void) | null = null;
	sent: string[] = [];

	constructor(
		readonly url: string,
		readonly protocols?: string[]
	) {
		FakeWebSocket.instances.push(this);
	}

	send(data: string): void {
		this.sent.push(data);
	}

	close(): void {
		this.readyState = FakeWebSocket.CLOSED;
	}

	/** サーバー側から開く。 */
	open(): void {
		this.readyState = FakeWebSocket.OPEN;
		this.onopen?.();
	}

	/** サーバー側（またはネットワーク）から閉じる。 */
	serverClose(code: number, reason = ''): void {
		this.readyState = FakeWebSocket.CLOSED;
		this.onclose?.({ code, reason });
	}
}

function latest(): FakeWebSocket {
	const ws = FakeWebSocket.instances.at(-1);
	if (!ws) throw new Error('WebSocket がまだ作られていない');
	return ws;
}

beforeEach(() => {
	vi.useFakeTimers();
	FakeWebSocket.instances = [];
	auth.token = 'tok-1';
	vi.stubGlobal('WebSocket', FakeWebSocket);
	vi.stubGlobal('location', { protocol: 'http:', host: 'hub.test' });
});

afterEach(() => {
	vi.useRealTimers();
	vi.unstubAllGlobals();
});

function start() {
	const onHalt = vi.fn();
	const onStatusChange = vi.fn();
	const stream = connectTagStream(
		{ onData: () => {}, onConfigChanged: () => {}, onStatusChange, onHalt },
		() => ['*']
	);
	return { stream, onHalt, onStatusChange };
}

/** 再接続の最大バックオフ（30 秒）より十分長く進める。 */
const WELL_PAST_BACKOFF_MS = 120_000;

describe('connectTagStream: close 1008 で再接続しない（#441）', () => {
	it('1008 + session_revoked は再接続せず、ログイン状態の確認を求める', () => {
		const { onHalt, onStatusChange } = start();
		expect(FakeWebSocket.instances).toHaveLength(1);
		latest().open();
		latest().serverClose(1008, 'session_revoked');

		vi.advanceTimersByTime(WELL_PAST_BACKOFF_MS);
		expect(FakeWebSocket.instances).toHaveLength(1);
		expect(onHalt).toHaveBeenCalledTimes(1);
		expect(onHalt).toHaveBeenCalledWith({ kind: 'recheckSession', reason: 'session_revoked' });
		// 画面が「接続中」のまま残らない。
		expect(onStatusChange).toHaveBeenLastCalledWith(false, 1008);
	});

	it.each(['api_key_revoked', 'api_key_expired', 'api_key_tripped', 'api_key_not_found', 'x'])(
		'1008 + %s は再接続せず、理由を渡す',
		(reason) => {
			const { onHalt } = start();
			latest().open();
			latest().serverClose(1008, reason);

			vi.advanceTimersByTime(WELL_PAST_BACKOFF_MS);
			expect(FakeWebSocket.instances).toHaveLength(1);
			expect(onHalt).toHaveBeenCalledTimes(1);
			expect(onHalt.mock.calls[0][0]).toMatchObject({ kind: 'halt', reason });
		}
	);

	it('ローカル管理の grant のトークンでも /api/v1/stream に bearer で繋ぎ、1008 + session_revoked で止まる', () => {
		auth.token = 'grant-token';
		const { onHalt } = start();
		expect(latest().url).toBe('ws://hub.test/api/v1/stream');
		expect(latest().protocols).toEqual(['bearer', 'grant-token']);
		latest().open();
		latest().serverClose(1008, 'session_revoked');

		vi.advanceTimersByTime(WELL_PAST_BACKOFF_MS);
		expect(FakeWebSocket.instances).toHaveLength(1);
		expect(onHalt).toHaveBeenCalledWith({
			kind: 'recheckSession',
			reason: 'session_revoked'
		});
	});

	it('resume() で止まった購読を再開する（すぐに接続し、購読し直す）', () => {
		const { stream } = start();
		latest().open();
		latest().serverClose(1008, 'api_key_revoked');
		expect(FakeWebSocket.instances).toHaveLength(1);

		stream.resume();
		expect(FakeWebSocket.instances).toHaveLength(2);
		expect(latest().url).toBe('ws://hub.test/api/v1/stream');
		expect(latest().protocols).toEqual(['bearer', 'tok-1']);
		latest().open();
		expect(JSON.parse(latest().sent[0])).toMatchObject({ op: 'subscribe', tags: ['*'] });

		// 2 回目の resume() は止まっていないので何もしない。
		stream.resume();
		expect(FakeWebSocket.instances).toHaveLength(2);
	});

	it('disconnect() の後の resume() は何もしない（画面を離れた後に確認が終わっても繋がない）', () => {
		const { stream } = start();
		latest().open();
		latest().serverClose(1008, 'session_revoked');
		stream.disconnect();
		stream.resume();
		vi.advanceTimersByTime(WELL_PAST_BACKOFF_MS);
		expect(FakeWebSocket.instances).toHaveLength(1);
	});

	it('disconnect() した古いソケットの遅れた close は、新しい接続の状態を上書きしない', () => {
		const a = start();
		const socketA = latest();
		socketA.open();
		a.stream.disconnect();
		a.onStatusChange.mockClear();

		const b = start();
		const socketB = latest();
		socketB.open();
		expect(b.onStatusChange).toHaveBeenLastCalledWith(true);

		// 古い接続 A の close が、B の open の後に届く。
		socketA.serverClose(1006);
		expect(a.onStatusChange).not.toHaveBeenCalled();
		expect(b.onStatusChange).toHaveBeenCalledTimes(1);
		expect(b.onStatusChange).toHaveBeenLastCalledWith(true);

		// A の再接続は予約されない（B のソケットだけ）。
		vi.advanceTimersByTime(WELL_PAST_BACKOFF_MS);
		expect(FakeWebSocket.instances).toHaveLength(2);
	});

	it('止まっていないときの resume() は何もしない', () => {
		const { stream } = start();
		latest().open();
		stream.resume();
		expect(FakeWebSocket.instances).toHaveLength(1);
	});
});

describe('connectTagStream: 通常の切断は従来どおり再接続する', () => {
	it.each([1006, 1000, 1001, 1011, 1013])('close %i は再接続する', (code) => {
		const { onHalt } = start();
		latest().open();
		latest().serverClose(code, '');
		expect(FakeWebSocket.instances).toHaveLength(1);

		// 初回のバックオフは 1 秒。
		vi.advanceTimersByTime(1000);
		expect(FakeWebSocket.instances).toHaveLength(2);
		expect(onHalt).not.toHaveBeenCalled();
	});

	it('1006 の理由文が session_revoked でも再接続する（コードで判断する）', () => {
		const { onHalt } = start();
		latest().open();
		latest().serverClose(1006, 'session_revoked');
		vi.advanceTimersByTime(1000);
		expect(FakeWebSocket.instances).toHaveLength(2);
		expect(onHalt).not.toHaveBeenCalled();
	});

	it('1008 で止まった後に resume() し、次の 1006 はまた再接続する', () => {
		const { stream, onHalt } = start();
		latest().open();
		latest().serverClose(1008, 'session_revoked');
		stream.resume();
		latest().open();
		latest().serverClose(1006, '');
		vi.advanceTimersByTime(1000);
		expect(FakeWebSocket.instances).toHaveLength(3);
		expect(onHalt).toHaveBeenCalledTimes(1);
	});
});

describe('connectTagStream + streamViewReducer: 停止中の表の表示（#441 レビュー対応）', () => {
	it('良好な値 → 未知の理由の 1008 → 最終受信値の表示 → 再接続ボタン → スナップショットで通常へ', () => {
		let view = initialStreamView();
		const dispatch = (event: StreamViewEvent) => {
			view = streamViewReducer(view, event);
		};
		// モニタ画面（`monitor/+page.svelte`）と同じ配線。
		const stream = connectTagStream(
			{
				onData: () => dispatch({ type: 'data' }),
				onConfigChanged: () => {},
				onStatusChange: (connected, code) =>
					dispatch(connected ? { type: 'connected' } : { type: 'disconnected', code }),
				onHalt: (action) => dispatch({ type: 'halted', action })
			},
			() => ['*']
		);
		const row = { v: 42, q: 'good', unit: null };
		const shown = () => monitorCellDisplay(row, cellDisplayMode(view));
		const snapshot = (v: number) =>
			latest().onmessage?.({
				data: JSON.stringify({ op: 'data', id: 1, values: [{ tag: 'a', v, q: 'good', t: v }] })
			});

		latest().open();
		snapshot(42);
		expect(shown()).toEqual({ value: '42', qualityClass: 'good', qualityLabel: '良好' });

		latest().serverClose(1008, 'e2e_unknown');
		vi.advanceTimersByTime(WELL_PAST_BACKOFF_MS);
		expect(FakeWebSocket.instances).toHaveLength(1);
		expect(shown()).toEqual({
			value: '42',
			qualityClass: 'stale',
			qualityLabel: '陳腐化（受信時: 良好）'
		});

		// 画面の「再接続」ボタン（`resumeStream`）と同じ順。
		dispatch({ type: 'resumed' });
		stream.resume();
		expect(FakeWebSocket.instances).toHaveLength(2);
		expect(shown().value).toBe('--');
		latest().open();
		expect(shown().value).toBe('--');
		snapshot(43);
		expect(shown()).toEqual({ value: '42', qualityClass: 'good', qualityLabel: '良好' });
	});
});

describe('connectTagStream: 切れている間の失効（#445、再接続が続けて失敗したときの確認）', () => {
	/** 再接続の待ち（1 秒 → 2 秒 → 4 秒 …、上限 30 秒）。 */
	const BACKOFF_MS = [1000, 2000, 4000, 8000, 16000, 30000, 30000];

	function deferred<T>() {
		let resolve: (value: T) => void = () => {};
		const promise = new Promise<T>((res) => {
			resolve = res;
		});
		return { promise, resolve };
	}

	function startWithProbe(probe: () => Promise<SessionProbeResult>) {
		const onHalt = vi.fn();
		const onStatusChange = vi.fn();
		const probeSession = vi.fn(probe);
		const stream = connectTagStream(
			{ onData: () => {}, onConfigChanged: () => {}, onStatusChange, onHalt, probeSession },
			() => ['*']
		);
		return { stream, onHalt, onStatusChange, probeSession };
	}

	/** 開いていた接続が 1006 で切れる（ここは失敗に数えない）。 */
	function dropOpenConnection(): void {
		latest().open();
		latest().serverClose(1006);
	}

	/** `attempt` 回目（0 始まり）の再接続を待ち、開く前に 1006 で閉じる（= 拒否された）。 */
	function rejectReconnect(attempt: number): void {
		const before = FakeWebSocket.instances.length;
		vi.advanceTimersByTime(BACKOFF_MS[attempt]);
		expect(FakeWebSocket.instances).toHaveLength(before + 1);
		latest().serverClose(1006);
	}

	const flush = () => vi.advanceTimersByTimeAsync(0);

	it('1006 が 2 回続いたら確認を 1 回だけ呼ぶ（確認中にまた失敗しても重ねない）', () => {
		const { probeSession } = startWithProbe(() => new Promise(() => {}));
		dropOpenConnection();
		expect(probeSession).not.toHaveBeenCalled();
		rejectReconnect(0);
		expect(probeSession).not.toHaveBeenCalled();
		rejectReconnect(1);
		expect(probeSession).toHaveBeenCalledTimes(1);
		rejectReconnect(2);
		rejectReconnect(3);
		expect(probeSession).toHaveBeenCalledTimes(1);
	});

	it('通常の一時的な切断（1 回拒否されてから繋がる）では確認を呼ばない', async () => {
		const { probeSession, onHalt } = startWithProbe(async () => 'login');
		dropOpenConnection();
		rejectReconnect(0);
		vi.advanceTimersByTime(BACKOFF_MS[1]);
		latest().open();
		// 開いたので数え直す: また 1 回だけの失敗なら確かめない。
		latest().serverClose(1006);
		rejectReconnect(0);
		await flush();
		expect(probeSession).not.toHaveBeenCalled();
		expect(onHalt).not.toHaveBeenCalled();
	});

	it('有効（session）なら再接続を続け、数え直す（次の確認はまた 2 回失敗してから）', async () => {
		const { probeSession, onHalt } = startWithProbe(async () => 'session');
		dropOpenConnection();
		rejectReconnect(0);
		rejectReconnect(1);
		expect(probeSession).toHaveBeenCalledTimes(1);
		await flush();

		rejectReconnect(2);
		expect(probeSession).toHaveBeenCalledTimes(1);
		rejectReconnect(3);
		expect(probeSession).toHaveBeenCalledTimes(2);
		await flush();
		expect(onHalt).not.toHaveBeenCalled();

		// 再接続は続いていて、繋がれば通常どおり。
		vi.advanceTimersByTime(BACKOFF_MS[4]);
		latest().open();
		expect(FakeWebSocket.instances).toHaveLength(6);
	});

	it('失効（login）なら再接続をやめ、1008 + session_revoked と同じ確認の経路へ合流する', async () => {
		let view = initialStreamView();
		const dispatch = (event: StreamViewEvent) => {
			view = streamViewReducer(view, event);
		};
		const probeSession = vi.fn(async (): Promise<SessionProbeResult> => 'login');
		const onHalt = vi.fn((action: StreamHalt) => dispatch({ type: 'halted', action }));
		connectTagStream(
			{
				onData: () => {},
				onConfigChanged: () => {},
				onStatusChange: (connected, code) =>
					dispatch(connected ? { type: 'connected' } : { type: 'disconnected', code }),
				onHalt,
				probeSession
			},
			() => ['*']
		);
		dropOpenConnection();
		rejectReconnect(0);
		rejectReconnect(1);
		// 確認の結果を待つ間も「接続中」ではない。
		expect(view.connected).toBe(false);
		await flush();

		expect(onHalt).toHaveBeenCalledTimes(1);
		expect(onHalt).toHaveBeenCalledWith({ kind: 'recheckSession', reason: 'reconnect_rejected' });
		expect(view.connected).toBe(false);
		expect(cellDisplayMode(view)).toBe('halted');

		const count = FakeWebSocket.instances.length;
		vi.advanceTimersByTime(WELL_PAST_BACKOFF_MS);
		expect(FakeWebSocket.instances).toHaveLength(count);
		expect(probeSession).toHaveBeenCalledTimes(1);
	});

	it('失効が分かったときに開く途中のソケットがあれば捨て、resume() では 1 本だけ張り直す', async () => {
		const probe = deferred<SessionProbeResult>();
		const { stream, probeSession, onHalt } = startWithProbe(() => probe.promise);
		dropOpenConnection();
		rejectReconnect(0);
		rejectReconnect(1);
		expect(probeSession).toHaveBeenCalledTimes(1);
		// 確認の結果より先に、次の再接続が始まる（開く途中）。
		vi.advanceTimersByTime(BACKOFF_MS[2]);
		const connecting = latest();
		expect(connecting.readyState).toBe(FakeWebSocket.CONNECTING);

		probe.resolve('login');
		await flush();
		expect(onHalt).toHaveBeenCalledTimes(1);
		expect(connecting.readyState).toBe(FakeWebSocket.CLOSED);
		expect(connecting.onclose).toBeNull();
		const count = FakeWebSocket.instances.length;
		vi.advanceTimersByTime(WELL_PAST_BACKOFF_MS);
		expect(FakeWebSocket.instances).toHaveLength(count);

		// ルートガードが「まだ有効」と判断したら、画面が resume() する。
		stream.resume();
		expect(FakeWebSocket.instances).toHaveLength(count + 1);
		vi.advanceTimersByTime(WELL_PAST_BACKOFF_MS);
		expect(FakeWebSocket.instances).toHaveLength(count + 1);
	});

	it.each([
		['unverified', async (): Promise<SessionProbeResult> => 'unverified'],
		['reject', (): Promise<SessionProbeResult> => Promise.reject(new Error('boom'))]
	])(
		'照合できない（%s）なら、バックオフを守って再接続を続け、確認は再接続の待ちごとに高々 1 回',
		async (_label, probe) => {
			const probeTimes: number[] = [];
			const { probeSession, onHalt } = startWithProbe(() => {
				probeTimes.push(Date.now());
				return probe();
			});
			dropOpenConnection();
			for (let attempt = 0; attempt < BACKOFF_MS.length; attempt++) {
				rejectReconnect(attempt);
				await flush();
			}
			expect(onHalt).not.toHaveBeenCalled();
			// 2 回目の失敗から毎回（= 再接続の待ちごとに 1 回）。
			expect(probeSession).toHaveBeenCalledTimes(BACKOFF_MS.length - 1);
			const gaps = probeTimes.slice(1).map((t, i) => t - probeTimes[i]);
			expect(gaps).toEqual(BACKOFF_MS.slice(2));
		}
	);

	it('確認の結果が返る前に接続が開いたら、その結果（login）で止めない', async () => {
		const probe = deferred<SessionProbeResult>();
		const { onHalt } = startWithProbe(() => probe.promise);
		dropOpenConnection();
		rejectReconnect(0);
		rejectReconnect(1);
		vi.advanceTimersByTime(BACKOFF_MS[2]);
		const socket = latest();
		socket.open();

		probe.resolve('login');
		await flush();
		expect(onHalt).not.toHaveBeenCalled();
		expect(socket.readyState).toBe(FakeWebSocket.OPEN);
	});

	it('disconnect() の後に返った結果では何もしない', async () => {
		const probe = deferred<SessionProbeResult>();
		const { stream, onHalt } = startWithProbe(() => probe.promise);
		dropOpenConnection();
		rejectReconnect(0);
		rejectReconnect(1);
		stream.disconnect();
		probe.resolve('login');
		await flush();
		expect(onHalt).not.toHaveBeenCalled();
	});
});

describe('connectTagStream: #447 のレビュー対応（トークンの消失・確認の最中の失敗）', () => {
	const flush = () => vi.advanceTimersByTimeAsync(0);

	function deferred<T>() {
		let resolve: (value: T) => void = () => {};
		const promise = new Promise<T>((res) => {
			resolve = res;
		});
		return { promise, resolve };
	}

	function startWithProbe(probe: () => Promise<SessionProbeResult>) {
		const onHalt = vi.fn();
		const probeSession = vi.fn(probe);
		const stream = connectTagStream(
			{ onData: () => {}, onConfigChanged: () => {}, onHalt, probeSession },
			() => ['*']
		);
		return { stream, onHalt, probeSession };
	}

	it('再接続の最中にトークンが消えたら、待ち続けずに確認（token_cleared）へ進む', () => {
		const { onHalt } = startWithProbe(async () => 'session');
		latest().open();
		latest().serverClose(1006);
		// 例: 見捨てた確認や別の画面の check() が 401 で消した・別のタブでログアウトした。
		auth.token = null;

		vi.advanceTimersByTime(1000);
		expect(onHalt).toHaveBeenCalledTimes(1);
		expect(onHalt).toHaveBeenCalledWith({ kind: 'recheckSession', reason: 'token_cleared' });
		const count = FakeWebSocket.instances.length;
		vi.advanceTimersByTime(WELL_PAST_BACKOFF_MS);
		expect(FakeWebSocket.instances).toHaveLength(count);
		expect(onHalt).toHaveBeenCalledTimes(1);
	});

	it('ルートガードが「有効」と判断して resume() したら（ログインし直していた）、新しいトークンで繋ぐ', () => {
		const { stream, onHalt } = startWithProbe(async () => 'session');
		latest().open();
		latest().serverClose(1006);
		auth.token = null;
		vi.advanceTimersByTime(1000);
		expect(onHalt).toHaveBeenCalledTimes(1);

		auth.token = 'tok-2';
		stream.resume();
		expect(latest().protocols).toEqual(['bearer', 'tok-2']);
		expect(onHalt).toHaveBeenCalledTimes(1);
	});

	it('最初の接続の前の未ログインの待ちは、確認へ進まずに待つ（ログインしたら繋ぐ）', () => {
		auth.token = null;
		const { onHalt } = startWithProbe(async () => 'session');
		expect(FakeWebSocket.instances).toHaveLength(0);
		vi.advanceTimersByTime(5000);
		expect(onHalt).not.toHaveBeenCalled();
		expect(FakeWebSocket.instances).toHaveLength(0);

		auth.token = 'tok-1';
		vi.advanceTimersByTime(500);
		expect(FakeWebSocket.instances).toHaveLength(1);
	});

	it('ローカル管理の grant のトークンも同じ運び方で付ける（トークン無しの接続は無い）', () => {
		auth.token = 'grant-token';
		startWithProbe(async () => 'session');
		expect(latest().url).toBe('ws://hub.test/api/v1/stream');
		expect(latest().protocols).toEqual(['bearer', 'grant-token']);
	});

	it('確認（有効）の最中に 2 回失敗していたら、結果の後すぐにもう一度確かめる', async () => {
		const first = deferred<SessionProbeResult>();
		let calls = 0;
		const { probeSession, onHalt } = startWithProbe(() => {
			calls += 1;
			return calls === 1 ? first.promise : Promise.resolve('login');
		});
		latest().open();
		latest().serverClose(1006);
		for (const delay of [1000, 2000]) {
			vi.advanceTimersByTime(delay);
			latest().serverClose(1006);
		}
		expect(probeSession).toHaveBeenCalledTimes(1);
		// 確認の最中にさらに 2 回失敗（確認は重ねない）。
		for (const delay of [4000, 8000]) {
			vi.advanceTimersByTime(delay);
			latest().serverClose(1006);
		}
		expect(probeSession).toHaveBeenCalledTimes(1);

		// 始める前の失敗についての「有効」は、始めた後の失敗を打ち消さない。
		first.resolve('session');
		await flush();
		expect(probeSession).toHaveBeenCalledTimes(2);
		expect(onHalt).toHaveBeenCalledWith({ kind: 'recheckSession', reason: 'reconnect_rejected' });
	});

	it('確認の最中に接続が開いて結果を捨てたとき、新しい世代の失敗が確認に値すればすぐに確かめる', async () => {
		const first = deferred<SessionProbeResult>();
		let calls = 0;
		const { probeSession } = startWithProbe(() => {
			calls += 1;
			return calls === 1 ? first.promise : new Promise(() => {});
		});
		latest().open();
		latest().serverClose(1006);
		vi.advanceTimersByTime(1000);
		latest().serverClose(1006);
		vi.advanceTimersByTime(2000);
		latest().serverClose(1006);
		expect(probeSession).toHaveBeenCalledTimes(1);
		// 開いて（世代が進む）、また切れ、2 回失敗する。
		vi.advanceTimersByTime(4000);
		latest().open();
		latest().serverClose(1006);
		vi.advanceTimersByTime(1000);
		latest().serverClose(1006);
		vi.advanceTimersByTime(2000);
		latest().serverClose(1006);
		expect(probeSession).toHaveBeenCalledTimes(1);

		first.resolve('login');
		await flush();
		// 古い login では止めないが、新しい 2 回の失敗は確かめる。
		expect(probeSession).toHaveBeenCalledTimes(2);
	});
});

describe('connectTagStream: タグ ID での購読（#1254、PR #1282 の再レビュー）', () => {
	it('ids を返せば ids だけを送り、購読し直しでも同じ形で送る', () => {
		const stream = connectTagStream(
			{ onData: () => {}, onConfigChanged: () => {}, onHalt: () => {} },
			() => ({ ids: [3, 1] })
		);
		latest().open();
		const first = JSON.parse(latest().sent[0]);
		expect(first).toEqual({ op: 'subscribe', id: 1, ids: [3, 1], mode: 'on_change' });
		stream.resubscribe();
		const again = JSON.parse(latest().sent.at(-1)!);
		expect(again).toEqual({ op: 'subscribe', id: 2, ids: [3, 1], mode: 'on_change' });
		stream.disconnect();
	});
});

describe('connectTagStream: 購読 id の照合とスナップショット（#1255）', () => {
	type Frame = { tag: string; v: number; q: string; t: number };
	const frame = (id: number, values: Frame[]) => ({
		data: JSON.stringify({ op: 'data', id, values })
	});
	const val = (tag: string, v: number): Frame => ({ tag, v, q: 'good', t: v });

	function startWithValues() {
		let cache = new Map<string, RowValue>();
		const infos: boolean[] = [];
		const stream = connectTagStream(
			{
				onData: (values, { snapshot }) => {
					infos.push(snapshot);
					cache = replaceOrMergeTagValues(cache, values, snapshot);
				},
				onConfigChanged: () => {},
				onHalt: () => {}
			},
			() => ['*']
		);
		return { stream, infos, cache: () => cache };
	}

	it('旧 id のフレームは捨て、新 id の空のスナップショットで置き換え、差分はマージする', () => {
		const { stream, infos, cache } = startWithValues();
		latest().open();
		latest().onmessage?.(frame(1, [val('a', 1)]));
		expect([...cache().keys()]).toEqual(['a']);
		expect(infos).toEqual([true]);

		stream.resubscribe(); // id 2
		// 購読し直した後に届く旧購読（id 1）のフレームは通さない。
		latest().onmessage?.(frame(1, [val('a', 9)]));
		expect(infos).toEqual([true]);
		expect(cache().get('a')?.v).toBe(1);

		// 新 id の空のスナップショットで古い値が消える。
		latest().onmessage?.(frame(2, []));
		expect(infos).toEqual([true, true]);
		expect(cache().size).toBe(0);

		// 以降は差分としてマージ。
		latest().onmessage?.(frame(2, [val('b', 2)]));
		latest().onmessage?.(frame(2, [val('c', 3)]));
		expect(infos).toEqual([true, true, false, false]);
		expect([...cache().keys()].sort()).toEqual(['b', 'c']);
	});

	it('id の無いフレームも捨てる', () => {
		const { infos } = startWithValues();
		latest().open();
		latest().onmessage?.({ data: JSON.stringify({ op: 'data', values: [] }) });
		expect(infos).toEqual([]);
	});

	it('再接続した新しいソケットの最初の data はスナップショット、旧ソケットのフレームは捨てる', () => {
		const { infos, cache } = startWithValues();
		const first = latest();
		first.open();
		first.onmessage?.(frame(1, [val('a', 1)]));
		first.serverClose(1006);
		vi.advanceTimersByTime(60_000);
		expect(FakeWebSocket.instances).toHaveLength(2);
		const second = latest();
		second.open();
		// 旧ソケットの遅れて届いたフレーム。
		first.onmessage?.(frame(1, [val('a', 7)]));
		expect(infos).toEqual([true]);
		second.onmessage?.(frame(1, [val('z', 5)]));
		expect(infos).toEqual([true, true]);
		expect([...cache().keys()]).toEqual(['z']);
	});
});

describe('connectTagStream + streamViewReducer: 購読の拒否（#1254、PR #1282 のレビュー）', () => {
	const errorFrame = (id: number, code = 'unknown_tag', detail = '未知のタグです: a.b.c') => ({
		data: JSON.stringify({ op: 'error', id, code, detail })
	});
	const dataFrame = (id: number) => ({
		data: JSON.stringify({ op: 'data', id, values: [{ tag: 'a', v: 1, q: 'good', t: 1 }] })
	});

	function startWithView() {
		let view = initialStreamView();
		const dispatch = (event: StreamViewEvent) => {
			view = streamViewReducer(view, event);
		};
		const onRejected = vi.fn((code: string, detail: string) =>
			dispatch({ type: 'rejected', code, detail })
		);
		const stream = connectTagStream(
			{
				onData: () => dispatch({ type: 'data' }),
				onConfigChanged: () => {},
				onStatusChange: (connected, code) =>
					dispatch(connected ? { type: 'connected' } : { type: 'disconnected', code }),
				onHalt: (action) => dispatch({ type: 'halted', action }),
				onRejected
			},
			() => ['*']
		);
		return { stream, onRejected, view: () => view, dispatch };
	}

	it('今の購読への error で拒否の状態になり、「更新中」と出さない。購読し直しのスナップショットで戻る', () => {
		const { stream, onRejected, view, dispatch } = startWithView();
		latest().open();
		latest().onmessage?.(errorFrame(1));
		expect(onRejected).toHaveBeenCalledWith('unknown_tag', '未知のタグです: a.b.c');
		const line = streamStatusLine(view());
		expect(line.kind).toBe('rejected');
		expect(line.warning).toBe(true);
		expect(line.resumable).toBe(true);
		expect(line.text).toContain('unknown_tag');
		expect(line.text).toContain('未知のタグです: a.b.c');
		expect(line.text).not.toContain('更新中');
		expect(cellDisplayMode(view())).toBe('awaitingSnapshot');

		// 購読し直し（画面の「再接続」・パターンの変化と同じ順）。data が来るまでは拒否のまま。
		stream.resubscribe();
		dispatch({ type: 'resubscribed' });
		expect(streamStatusLine(view()).kind).toBe('rejected');
		latest().onmessage?.(dataFrame(2));
		expect(streamStatusLine(view()).kind).toBe('connected');
		expect(cellDisplayMode(view())).toBe('live');
	});

	it('古い購読 id・id の無い error は無視する', () => {
		const { stream, onRejected, view } = startWithView();
		latest().open();
		stream.resubscribe(); // id 2
		latest().onmessage?.(errorFrame(1));
		latest().onmessage?.({
			data: JSON.stringify({ op: 'error', code: 'invalid_request', detail: 'x' })
		});
		expect(onRejected).not.toHaveBeenCalled();
		latest().onmessage?.(dataFrame(2));
		expect(streamStatusLine(view()).kind).toBe('connected');
	});

	it('旧ソケット宛ての error は無視する', () => {
		const { onRejected } = startWithView();
		const first = latest();
		first.open();
		first.serverClose(1006);
		vi.advanceTimersByTime(60_000);
		latest().open();
		first.onmessage?.(errorFrame(1));
		expect(onRejected).not.toHaveBeenCalled();
	});
});
