/**
 * 運転の状態と操作（#1210 共通運転バー、Svelte 5 runes）。ヘッダーの運転バーと状態画面
 * （「収集の開始・停止」「Windows サービス」）が**同じ 1 つ**を使う。
 *
 * - **取得**: `(app)/+layout.svelte` が `acquire()` で寿命を持ち、`GET /api/status` を
 *   3 秒ごと（`serialPoller`: 重ねない・古い応答で新しい状態を上書きしない）に取る。
 *   状態画面は取り直さず、ここの `status` を読む。ローカルシェルでは `host_switch_status`
 *   も同じ周期で取り、切替の進行イベントの listen も 1 つだけ（`release` で外す）。
 * - **操作**: 収集の開始・停止・全 PLC シミュレーション、サービスの切替・設定モードへの
 *   復旧。busy・進行状況はここに 1 つだけあるので、ヘッダーと状態画面から同時に二重に
 *   操作できない。確認文・API・可否の判定は状態画面にあったものと同じ（`runControlView.ts`）。
 * - 取得に失敗したら `statusFailed` を立てる（運転バーは古い「運転中」を出さない）。
 */
import { untrack } from 'svelte';
import { isProviderError } from '@banto/admin-core';
import { toastStore } from '#lib/toast.svelte.js';
import { sessionStore } from '#lib/session.svelte.js';
import { isAdmin } from '#lib/permissions.js';
import { getHubStatus, type StatusResponse } from './hubStatus';
import { createSerialPoller, type SerialPoller } from './serialPoller';
import { isVirtualConnection, listPlcConnections } from './tagRegistryAdmin';
import {
	startAllSimulationCollection,
	startCollection,
	stopCollection
} from './collectionControlAdmin';
import {
	canRestoreSettingMode,
	canSwitchToDesktop,
	canSwitchToService,
	canToggleAutostart,
	fallbackNotice,
	hostSwitchDisabledReason,
	PAUSE_NOTE,
	type HostSwitchGateInput
} from './hostSwitchGate';
import {
	describeInvokeError,
	getHostSwitchStatus,
	isLocalShell,
	listenHostSwitchProgress,
	restoreSettingMode,
	switchToDesktop,
	switchToService,
	type HostSwitchProgress,
	type HostSwitchStatus
} from './hostSwitchShell';
import {
	buildHostSwitchGateInput,
	canStartCollection,
	canStopCollection,
	isCollectionTransitioning,
	START_ALL_SIMULATION_CONFIRM_TEXT,
	startCollectionConfirmText,
	STOP_COLLECTION_CONFIRM_TEXT
} from './runControlView';

export const RUN_CONTROL_POLL_INTERVAL_MS = 3000;

function errorMessage(err: unknown): string {
	return isProviderError(err) ? err.message : String(err);
}

export class RunControlStore {
	/** 最後に取れた `GET /api/status`。取得に失敗しても消さない（状態画面は従来どおり直前の値を出す）。 */
	status: StatusResponse | null = $state(null);
	/** 直近の取得が失敗か（次に成功するまで true）。運転バーはこれが true の間、状態を出さない。 */
	statusFailed = $state(false);
	/** 直近の失敗の文（`statusFailed` のとき）。 */
	statusError: string | null = $state(null);
	/** 失敗の回数（状態画面のトーストの合図）。 */
	statusFailureSeq = $state(0);
	/** 成功か失敗のどちらかが 1 回でも返ったか（「読み込み中」の判定）。 */
	statusSettled = $state(false);

	collectionBusy = $state(false);

	hostSwitch: HostSwitchStatus | null = $state(null);
	hostSwitchBusy = $state(false);
	hostProgress: HostSwitchProgress | null = $state(null);
	hostSwitchError: string | null = $state(null);
	/** #661 661-5: 最後に終わった切替・見張りが知らせた Fallback の理由。 */
	hostFallbackCause: string | null = $state(null);

	/** ローカルシェル（Tauri の中）か。試験が差し替えられるよう readonly にしない。 */
	localShell: boolean = isLocalShell();

	#users = 0;
	#statusPoller: SerialPoller | null = null;
	#hostPoller: SerialPoller | null = null;
	#unlisten: (() => void) | null = null;
	#listenGeneration = 0;
	#requestSeq = 0;
	#hostRequestSeq = 0;
	/** acquire の寿命の世代（寿命をまたいだ古い失敗で、新しい寿命の busy を下ろさない）。 */
	#lifetime = 0;
	/** 収集の操作の所有の印。`#start()` と操作の開始で進み、finally は自分の印のときだけ busy を下ろす。 */
	#collectionOwner = 0;

	// --- 派生 ------------------------------------------------------------

	get isAdmin(): boolean {
		return isAdmin(sessionStore.role);
	}

	get transitioning(): boolean {
		return isCollectionTransitioning(this.status);
	}

	get canStart(): boolean {
		return canStartCollection(this.status);
	}

	get canStop(): boolean {
		return canStopCollection(this.status);
	}

	/** 切替の進行中か（ボタンの組を押せなくする）。 */
	get switching(): boolean {
		return this.hostSwitchBusy || this.hostSwitch?.switching === true;
	}

	/** 収集の操作を押せないか（操作中・切替中）。 */
	get collectionDisabled(): boolean {
		return this.collectionBusy || this.switching;
	}

	get gate(): HostSwitchGateInput {
		const status = this.status;
		return buildHostSwitchGateInput({
			isLocalShell: this.localShell,
			isAdmin: this.isAdmin,
			canOperate: this.hostSwitch?.canOperate,
			view: this.hostSwitch?.view ?? 'fallback',
			switching: this.switching,
			lastConfigError: status?.last_config_error ?? null,
			hasRevision: status != null && typeof status.revision === 'number'
		});
	}

	/** 収集の操作中は切替も始めさせない（二重操作の防止）。 */
	get allowSwitchToService(): boolean {
		return !this.collectionBusy && canSwitchToService(this.gate);
	}

	get allowSwitchToDesktop(): boolean {
		return !this.collectionBusy && canSwitchToDesktop(this.gate);
	}

	get allowAutostart(): boolean {
		return canToggleAutostart(this.gate);
	}

	get allowRestoreSetting(): boolean {
		return canRestoreSettingMode(this.gate, this.hostFallbackCause);
	}

	get disabledReason(): string | null {
		return hostSwitchDisabledReason(this.gate);
	}

	get hostNotice() {
		return fallbackNotice(this.hostFallbackCause);
	}

	// --- 取得 ------------------------------------------------------------

	#applyStatus(seq: number, value: StatusResponse): void {
		// 古い応答（後から始めた取得が先に決着した）は捨てる。
		if (seq !== this.#requestSeq) return;
		this.status = value;
		this.statusFailed = false;
		this.statusError = null;
		this.statusSettled = true;
	}

	#failStatus(seq: number, err: unknown): void {
		if (seq !== this.#requestSeq) return;
		this.statusFailed = true;
		this.statusError = errorMessage(err);
		this.statusFailureSeq += 1;
		this.statusSettled = true;
	}

	/** 1 回だけ取り直す（操作の直後）。失敗しても reject しない。 */
	async refresh(): Promise<boolean> {
		const seq = ++this.#requestSeq;
		try {
			const value = await getHubStatus();
			this.#applyStatus(seq, value);
			return true;
		} catch (err) {
			this.#failStatus(seq, err);
			return false;
		}
	}

	async refreshHostSwitch(): Promise<void> {
		if (!this.localShell) {
			this.hostSwitch = null;
			return;
		}
		const seq = ++this.#hostRequestSeq;
		try {
			const next = await getHostSwitchStatus();
			if (seq !== this.#hostRequestSeq) return;
			this.hostSwitch = next;
			this.hostFallbackCause = next.fallbackCause ?? null;
		} catch (err) {
			if (seq !== this.#hostRequestSeq) return;
			this.hostSwitchError = describeInvokeError(err);
		}
	}

	/**
	 * 取得の寿命を借りる。最初の 1 人で周期取得と進行イベントの listen を始め、最後の 1 人が
	 * `release` すると止める。
	 */
	acquire(): () => void {
		this.#users += 1;
		// effect の中から呼ばれても、最初の取得が読む state を effect の依存にしない。
		if (this.#users === 1) untrack(() => this.#start());
		let released = false;
		return () => {
			if (released) return;
			released = true;
			this.#users -= 1;
			if (this.#users === 0) this.#stop();
		};
	}

	#start(): void {
		// 前の寿命の一時状態を持ち越さない（切替で Hub が入れ替わった後の古い「運転中」・busy）。
		this.#lifetime += 1;
		this.#requestSeq += 1;
		this.#hostRequestSeq += 1;
		this.status = null;
		this.statusFailed = false;
		this.statusError = null;
		this.statusSettled = false;
		this.statusFailureSeq = 0;
		this.hostSwitch = null;
		this.hostSwitchBusy = false;
		// 前の寿命の収集の操作が決着しなくても、busy を持ち越さない（所有も無効にする）。
		this.#collectionOwner += 1;
		this.collectionBusy = false;
		this.hostProgress = null;
		this.hostSwitchError = null;
		this.hostFallbackCause = null;
		let pollSeq = 0;
		this.#statusPoller = createSerialPoller<{ seq: number; value: StatusResponse }>({
			intervalMs: RUN_CONTROL_POLL_INTERVAL_MS,
			run: async (signal) => {
				const seq = (pollSeq = ++this.#requestSeq);
				return { seq, value: await getHubStatus(signal) };
			},
			onResult: ({ seq, value }) => this.#applyStatus(seq, value),
			onError: (err) => this.#failStatus(pollSeq, err)
		});
		if (!this.localShell) return;
		this.#hostPoller = createSerialPoller<void>({
			intervalMs: RUN_CONTROL_POLL_INTERVAL_MS,
			run: async () => {
				// 切替中はシェルの状態を取り直さない（進行イベントが正）。
				if (!this.hostSwitchBusy) await this.refreshHostSwitch();
			}
		});
		const generation = ++this.#listenGeneration;
		void listenHostSwitchProgress((ev) => this.#onProgress(ev)).then((fn) => {
			if (generation === this.#listenGeneration && this.#users > 0) this.#unlisten = fn;
			else fn();
		});
	}

	#stop(): void {
		// 寿命も進める（次の `#start()` を待たず、止めた時点で待機中の操作を中止にする）。
		this.#lifetime += 1;
		// 止めた後に決着した古い応答は適用しない。
		this.#requestSeq += 1;
		this.#hostRequestSeq += 1;
		this.#statusPoller?.stop();
		this.#statusPoller = null;
		this.#hostPoller?.stop();
		this.#hostPoller = null;
		this.#listenGeneration += 1;
		this.#unlisten?.();
		this.#unlisten = null;
	}

	#onProgress(ev: HostSwitchProgress): void {
		this.hostProgress = ev;
		if (ev.error) this.hostSwitchError = ev.error;
		if (ev.done) {
			this.hostFallbackCause = ev.fallbackCause ?? null;
			this.hostSwitchBusy = false;
			void this.refreshHostSwitch();
			void this.refresh();
		} else {
			this.hostSwitchBusy = true;
		}
	}

	// --- 収集の操作（状態画面の handleStart/Stop と同じ確認文・API） -------------

	/**
	 * 押した時点の寿命とセッションの身元（`generation` は利用者・役割・種類が変わるか、ログアウト
	 * を挟むと進む。同じ利用者のログインし直しも別になる。トークンは使わない）。
	 */
	#captureContext(): { lifetime: number; generation: number | undefined } {
		return { lifetime: this.#lifetime, generation: sessionStore.generation };
	}

	/** 押した時点と同じ寿命・同じセッションで、今も管理者か。違えば await の後の続きをやめる。 */
	#sameContext(ctx: { lifetime: number; generation: number | undefined }): boolean {
		return (
			ctx.lifetime === this.#lifetime && ctx.generation === sessionStore.generation && this.isAdmin
		);
	}

	/**
	 * 収集の操作の共通の枠。二重に始めず、busy は「今の所有者」だけが下ろす（`#start()` が所有を
	 * 無効にするので、寿命をまたいだ古い操作の完了が新しい寿命の busy を下ろさない）。失敗の
	 * トーストも、押した時点と同じ寿命・セッションのときだけ出す。
	 */
	async #runCollectionOp(
		run: (ctx: { lifetime: number; generation: number | undefined }) => Promise<void>
	): Promise<void> {
		if (this.collectionDisabled) return;
		const owner = ++this.#collectionOwner;
		this.collectionBusy = true;
		const ctx = this.#captureContext();
		try {
			await run(ctx);
		} catch (err) {
			if (this.#sameContext(ctx)) toastStore.push('error', errorMessage(err));
		} finally {
			if (owner === this.#collectionOwner) this.collectionBusy = false;
		}
	}

	/** 確認 → API → 成功のトーストと取り直し。API の後に主が変わっていたら何も出さない。 */
	#runSimpleCollectionOp(
		confirmText: string,
		call: () => Promise<unknown>,
		successMessage: string
	): Promise<void> {
		return this.#runCollectionOp(async (ctx) => {
			if (!window.confirm(confirmText)) return;
			await call();
			if (!this.#sameContext(ctx)) return;
			toastStore.push('success', successMessage);
			await this.refresh();
		});
	}

	startCollectionWithConfirm(): Promise<void> {
		// 接続一覧を待つ間にログアウト・別の管理者のログインがありうるので、前の人の操作の続きを
		// 後の人の認証で実行しない（確認の前と、確認の後の POST の直前の両方で確かめる）。
		return this.#runCollectionOp(async (ctx) => {
			const connections = await listPlcConnections();
			if (!this.#sameContext(ctx)) return;
			const active = connections.filter((c) => c.enabled && !isVirtualConnection(c));
			const ok = window.confirm(
				startCollectionConfirmText({
					realCount: active.filter((c) => !c.simulation).length,
					simCount: active.filter((c) => c.simulation).length,
					writeEnabled: this.status?.write_enabled === true
				})
			);
			if (!ok || !this.#sameContext(ctx)) return;
			await startCollection();
			if (!this.#sameContext(ctx)) return;
			toastStore.push('success', '収集を開始しました');
			await this.refresh();
		});
	}

	startAllSimulationWithConfirm(): Promise<void> {
		return this.#runSimpleCollectionOp(
			START_ALL_SIMULATION_CONFIRM_TEXT,
			startAllSimulationCollection,
			'全PLCシミュレーションを開始しました'
		);
	}

	stopCollectionWithConfirm(): Promise<void> {
		return this.#runSimpleCollectionOp(
			STOP_COLLECTION_CONFIRM_TEXT,
			stopCollection,
			'収集を停止しました'
		);
	}

	// --- サービス切替（状態画面の handleSwitchTo* と同じ処理。確認はヘッダーだけが渡す） ----

	async #runSwitch(
		startMessage: string,
		run: () => Promise<void>,
		confirmText: string | null
	): Promise<void> {
		if (this.switching || this.collectionBusy) return;
		if (confirmText !== null && !window.confirm(confirmText)) return;
		const lifetime = this.#lifetime;
		this.hostSwitchBusy = true;
		this.hostSwitchError = null;
		this.hostProgress = { phase: 'starting', message: startMessage, done: false, error: null };
		try {
			await run();
		} catch (err) {
			const message = describeInvokeError(err);
			toastStore.push('error', message);
			// 寿命をまたいだ失敗は、新しい寿命の busy・エラーに触れない。
			if (lifetime !== this.#lifetime) return;
			this.hostSwitchBusy = false;
			this.hostSwitchError = message;
		}
	}

	/** `confirmText` を渡すと、始める前に `window.confirm` を挟む（ヘッダー用）。 */
	switchToService(confirmText: string | null = null): Promise<void> {
		return this.#runSwitch('運用モードへの切り替えを始めています…', switchToService, confirmText);
	}

	switchToDesktop(confirmText: string | null = null): Promise<void> {
		return this.#runSwitch('設定モードへの切り替えを始めています…', switchToDesktop, confirmText);
	}

	/** #661 661-5: 締まったまま止まっているときの [設定モードに戻す]（状態画面だけ）。 */
	restoreSettingMode(): Promise<void> {
		return this.#runSwitch(
			'設定モードに戻しています…',
			restoreSettingMode,
			`profile のファイルの保護を外し、設定モード（このアプリで Hub を動かす形）に戻します。\n\n` +
				`${PAUSE_NOTE}\n` +
				`戻らないときは、続けて Windows の管理者の許可（UAC）が求められます。`
		);
	}
}

export const runControl = new RunControlStore();
