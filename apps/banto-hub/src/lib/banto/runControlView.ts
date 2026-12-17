/**
 * 共通運転バー（#1210）と状態画面「収集の開始・停止」「Windows サービス」が共有する、
 * 純粋な判定・ラベル・確認文。副作用（API・confirm・toast）は `runControl.svelte.ts`。
 *
 * 状態画面の文言・判定を移したもの（変えていない）。ヘッダーの運転バーも同じ関数を使う。
 */
import { PAUSE_NOTE, type HostSwitchGateInput, type HostShellView } from './hostSwitchGate';

/** 運転バーが読む `GET /api/status` の一部。 */
export type CollectionStatusInput = {
	collection_state: string;
	collection_mode: string;
	last_runtime_error?: string | null;
};

const COLLECTION_STATE_LABELS: Record<string, string> = {
	stopped: '収集停止',
	starting: '開始中',
	stopping: '停止処理中',
	faulted: '異常停止'
};

/** 状態の表示名（`status` が無いときは `-`）。desktop-plan §9.7。 */
export function collectionStateLabel(status: CollectionStatusInput | null): string {
	if (!status) return '-';
	if (status.collection_state === 'running') {
		return status.collection_mode === 'all_simulation'
			? '全PLCシミュレーション運転中'
			: '設定どおり運転中';
	}
	return COLLECTION_STATE_LABELS[status.collection_state] ?? status.collection_state;
}

/** 状態画面の `dd` に付けるクラス（`ok` / `warn` / `bad` / 空）。 */
export function collectionStateClass(status: CollectionStatusInput | null): string {
	if (!status) return '';
	if (status.collection_state === 'running') {
		return status.collection_mode === 'all_simulation' ? 'warn' : 'ok';
	}
	if (status.collection_state === 'faulted') return 'bad';
	return '';
}

export function isCollectionTransitioning(status: CollectionStatusInput | null): boolean {
	return status?.collection_state === 'starting' || status?.collection_state === 'stopping';
}

/** 「開始」「運転」を出してよいか。faulted も再試行できる（専用の再試行 API は無い）。 */
export function canStartCollection(status: CollectionStatusInput | null): boolean {
	return (
		!isCollectionTransitioning(status) &&
		(status?.collection_state === 'stopped' || status?.collection_state === 'faulted')
	);
}

/** 「停止」を出してよいか（全 PLC シミュレーション運転中も含む）。 */
export function canStopCollection(status: CollectionStatusInput | null): boolean {
	return !isCollectionTransitioning(status) && status?.collection_state === 'running';
}

/** 収集を開始する前の確認文（desktop-plan §9.7）。 */
export function startCollectionConfirmText(input: {
	realCount: number;
	simCount: number;
	writeEnabled: boolean;
}): string {
	const writeLine = input.writeEnabled
		? 'PLC書き込み: 有効（書き込みを受け付けています）'
		: 'PLC書き込み: OFF';
	return (
		'設定どおり収集を開始しますか。\n\n' +
		`実PLC: ${input.realCount}接続 / 接続別SIM: ${input.simCount}接続\n` +
		'履歴: 実機由来値を記録 / 通常外部出力: 設定どおり\n' +
		writeLine
	);
}

export const START_ALL_SIMULATION_CONFIRM_TEXT =
	'全PLCシミュレーションを開始しますか。\n\n' +
	'実PLCには接続しません。実機履歴と通常外部出力へは記録しません。';

export const STOP_COLLECTION_CONFIRM_TEXT =
	'収集を停止します。履歴を flush し、PLC接続と通常の外部出力を停止します。\n\nよろしいですか？';

/** ヘッダーの「サービス運転」の確認文（状態画面のボタンは確認なし。ヘッダーは誤操作しやすいので挟む）。 */
export const SERVICE_START_CONFIRM_TEXT =
	'運用モード（サービスで Hub を動かす形）に切り替えます。\n\n' +
	`${PAUSE_NOTE}\n\nよろしいですか？`;

/** ヘッダーの「サービス停止」の確認文。 */
export const SERVICE_STOP_CONFIRM_TEXT =
	'サービスを止めて、設定モード（このアプリで Hub を動かす形）に戻します。\n\n' +
	`${PAUSE_NOTE}\n` +
	'戻した後は収集が停止したままです。再開するには「運転」を押してください。\n\nよろしいですか？';

/** シェルの `view` を 3 値に正規化する（知らない値は fallback）。 */
export function normalizeHostView(raw: string | null | undefined): HostShellView {
	return raw === 'desktop' || raw === 'service' || raw === 'fallback' ? raw : 'fallback';
}

/** ゲートの入力を作る（状態画面・運転バー共通）。 */
export function buildHostSwitchGateInput(input: {
	isLocalShell: boolean;
	isAdmin: boolean;
	canOperate: boolean | undefined;
	view: string | null | undefined;
	switching: boolean;
	lastConfigError: string | null | undefined;
	hasRevision: boolean;
}): HostSwitchGateInput {
	return {
		isLocalShell: input.isLocalShell,
		isAdmin: input.isAdmin,
		canOperate: input.canOperate ?? false,
		view: normalizeHostView(input.view),
		switching: input.switching,
		lastConfigError: input.lastConfigError ?? null,
		hasRevision: input.hasRevision
	};
}

export type RunBarTone = 'ok' | 'warn' | 'bad' | 'muted';

export type RunBarIndicator = {
	/** 色だけに頼らないためのアイコン文字（読み上げからは外す）。 */
	icon: string;
	label: string;
	/** `title` に出す補足。 */
	title: string;
	tone: RunBarTone;
};

/**
 * ヘッダーに出す状態の表示。取得に失敗しているとき（`failed`）は古い「運転中」を出さず、
 * 「状態を取得できません」にする。ただし直前に確かめた状態が全 PLC シミュレーション運転中
 * だったときだけは、警告の色と ⚠ を残し、今は不明だと断った上で最後に確かめた状態を添える
 * （実 PLC へつないでいない警告を、通信の失敗で消さない）。まだ一度も取れていないときは
 * 「状態を確認中」。
 */
export function runBarIndicator(
	status: CollectionStatusInput | null,
	failed: boolean
): RunBarIndicator {
	if (failed) {
		if (status?.collection_state === 'running' && status.collection_mode === 'all_simulation') {
			return {
				icon: '⚠',
				label: '状態を取得できません（最終確認: 全PLCシミュレーション）',
				title:
					'Hub の状態を取得できません。最後に確認したときは全PLCシミュレーション運転中で、' +
					'実PLCへは接続していませんでした。今の状態は不明です。再試行しています。' +
					'押すと状態画面を開きます。',
				tone: 'warn'
			};
		}
		return {
			icon: '？',
			label: '状態を取得できません',
			title: 'Hub の状態を取得できません。再試行しています。押すと状態画面を開きます。',
			tone: 'muted'
		};
	}
	if (!status) {
		return {
			icon: '…',
			label: '状態を確認中',
			title: 'Hub の状態を確認しています。',
			tone: 'muted'
		};
	}
	const label = collectionStateLabel(status);
	const runtimeError = status.last_runtime_error
		? `実行時エラー: ${status.last_runtime_error}`
		: null;
	switch (status.collection_state) {
		case 'running':
			if (status.collection_mode === 'all_simulation') {
				return {
					icon: '⚠',
					label,
					title:
						'実PLCへの接続、実機履歴、通常の外部出力への記録は行っていません。' +
						(runtimeError ? `\n${runtimeError}` : ''),
					tone: 'warn'
				};
			}
			return {
				icon: '●',
				label,
				title: runtimeError ?? '収集が設定どおり動いています。',
				tone: 'ok'
			};
		case 'starting':
			return { icon: '…', label, title: '収集を開始しています。', tone: 'muted' };
		case 'stopping':
			return { icon: '…', label, title: '収集を停止しています。', tone: 'muted' };
		case 'faulted':
			return {
				icon: '✖',
				label,
				title: runtimeError ?? '収集が異常で止まっています。',
				tone: 'bad'
			};
		case 'stopped':
			return { icon: '■', label, title: runtimeError ?? '収集は止まっています。', tone: 'muted' };
		default:
			return { icon: '？', label, title: runtimeError ?? label, tone: 'muted' };
	}
}

export type RunBarButtons = {
	/** 出すボタン（無ければ null）。 */
	collection: { kind: 'start' | 'stop'; label: '運転' | '停止' } | null;
	/** 押せないか（遷移中・操作中）。 */
	collectionDisabled: boolean;
};

/**
 * 「運転」「停止」の出し分け（管理者だけ。状態が取れていないときは出さない）。
 * 止まっている・異常停止は「運転」だけ、運転中は「停止」だけ。遷移中は次に押すはずの
 * ボタンを押せない形で出す（開始中は「停止」、停止処理中は「運転」）。
 */
export function runBarCollectionButtons(input: {
	status: CollectionStatusInput | null;
	failed: boolean;
	isAdmin: boolean;
	busy: boolean;
}): RunBarButtons {
	const { status, failed, isAdmin, busy } = input;
	if (!isAdmin || failed || !status) return { collection: null, collectionDisabled: true };
	if (canStartCollection(status)) {
		return { collection: { kind: 'start', label: '運転' }, collectionDisabled: busy };
	}
	if (canStopCollection(status)) {
		return { collection: { kind: 'stop', label: '停止' }, collectionDisabled: busy };
	}
	if (status.collection_state === 'starting') {
		return { collection: { kind: 'stop', label: '停止' }, collectionDisabled: true };
	}
	if (status.collection_state === 'stopping') {
		return { collection: { kind: 'start', label: '運転' }, collectionDisabled: true };
	}
	return { collection: null, collectionDisabled: true };
}

/** サービスの組のどちらを出すか（`view` が service なら「サービス停止」、それ以外は「サービス運転」）。 */
export function runBarServiceButton(view: string | null | undefined): {
	kind: 'stop' | 'start';
	label: 'サービス停止' | 'サービス運転';
} {
	return normalizeHostView(view) === 'service'
		? { kind: 'stop', label: 'サービス停止' }
		: { kind: 'start', label: 'サービス運転' };
}

/**
 * 状態画面の失敗トーストを出すか。取得が失敗中（`failed`）で、前に見た回数より増えたときだけ
 * 文を返す。回復後に画面を開いただけ・回復の瞬間には出さない。
 */
export function statusFailureToast(
	lastSeenSeq: number,
	state: { failed: boolean; seq: number; error: string | null }
): string | null {
	if (!state.failed || state.seq <= lastSeenSeq) return null;
	return state.error ?? '状態を取得できません';
}
