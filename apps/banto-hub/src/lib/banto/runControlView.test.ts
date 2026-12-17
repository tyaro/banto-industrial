import { describe, expect, it } from 'vitest';
import {
	buildHostSwitchGateInput,
	canStartCollection,
	canStopCollection,
	collectionStateClass,
	collectionStateLabel,
	runBarCollectionButtons,
	runBarIndicator,
	runBarServiceButton,
	SERVICE_START_CONFIRM_TEXT,
	SERVICE_STOP_CONFIRM_TEXT,
	startCollectionConfirmText,
	type CollectionStatusInput
} from './runControlView';
import { PAUSE_NOTE } from './hostSwitchGate';

const st = (
	collection_state: string,
	collection_mode = 'configured',
	last_runtime_error: string | null = null
): CollectionStatusInput => ({ collection_state, collection_mode, last_runtime_error });

describe('collectionStateLabel / Class（状態画面と同じ表）', () => {
	it('各状態の表示名', () => {
		expect(collectionStateLabel(null)).toBe('-');
		expect(collectionStateLabel(st('stopped'))).toBe('収集停止');
		expect(collectionStateLabel(st('starting'))).toBe('開始中');
		expect(collectionStateLabel(st('stopping'))).toBe('停止処理中');
		expect(collectionStateLabel(st('faulted'))).toBe('異常停止');
		expect(collectionStateLabel(st('running'))).toBe('設定どおり運転中');
		expect(collectionStateLabel(st('running', 'all_simulation'))).toBe(
			'全PLCシミュレーション運転中'
		);
		expect(collectionStateLabel(st('weird'))).toBe('weird');
	});

	it('クラス', () => {
		expect(collectionStateClass(st('running'))).toBe('ok');
		expect(collectionStateClass(st('running', 'all_simulation'))).toBe('warn');
		expect(collectionStateClass(st('faulted'))).toBe('bad');
		expect(collectionStateClass(st('stopped'))).toBe('');
		expect(collectionStateClass(null)).toBe('');
	});
});

describe('canStart / canStop', () => {
	it('停止・異常停止は開始だけ、運転中は停止だけ、遷移中はどちらも不可', () => {
		for (const s of ['stopped', 'faulted']) {
			expect(canStartCollection(st(s))).toBe(true);
			expect(canStopCollection(st(s))).toBe(false);
		}
		expect(canStartCollection(st('running'))).toBe(false);
		expect(canStopCollection(st('running'))).toBe(true);
		expect(canStopCollection(st('running', 'all_simulation'))).toBe(true);
		for (const s of ['starting', 'stopping']) {
			expect(canStartCollection(st(s))).toBe(false);
			expect(canStopCollection(st(s))).toBe(false);
		}
		expect(canStartCollection(null)).toBe(false);
		expect(canStopCollection(null)).toBe(false);
	});
});

describe('確認文', () => {
	it('開始の確認は件数と書込みの状態を出す', () => {
		const text = startCollectionConfirmText({ realCount: 2, simCount: 1, writeEnabled: false });
		expect(text).toContain('設定どおり収集を開始しますか。');
		expect(text).toContain('実PLC: 2接続 / 接続別SIM: 1接続');
		expect(text).toContain('PLC書き込み: OFF');
		expect(startCollectionConfirmText({ realCount: 0, simCount: 0, writeEnabled: true })).toContain(
			'PLC書き込み: 有効（書き込みを受け付けています）'
		);
	});

	it('サービスの確認文は一時停止の注記を含み、停止は収集が止まったままと再開の手順を書く', () => {
		expect(SERVICE_START_CONFIRM_TEXT).toContain(PAUSE_NOTE);
		expect(SERVICE_STOP_CONFIRM_TEXT).toContain(PAUSE_NOTE);
		expect(SERVICE_STOP_CONFIRM_TEXT).toContain('設定モード（このアプリで Hub を動かす形）');
		expect(SERVICE_STOP_CONFIRM_TEXT).toContain('収集が停止したまま');
		expect(SERVICE_STOP_CONFIRM_TEXT).toContain('「運転」');
	});
});

describe('runBarIndicator', () => {
	it('取得に失敗したら古い運転中を出さず「状態を取得できません」', () => {
		const i = runBarIndicator(st('running'), true);
		expect(i.label).toBe('状態を取得できません');
		expect(i.label).not.toContain('運転中');
	});

	it('全PLCシミュレーション運転中に取得が失敗したら、警告（⚠）を残して今は不明だと断る', () => {
		const i = runBarIndicator(st('running', 'all_simulation'), true);
		expect(i.icon).toBe('⚠');
		expect(i.tone).toBe('warn');
		expect(i.label).toBe('状態を取得できません（最終確認: 全PLCシミュレーション）');
		expect(i.title).toContain('実PLCへは接続していません');
		expect(i.title).toContain('今の状態は不明');
		expect(i.title).toContain('再試行');
	});

	it('取得の失敗から回復して別の状態が取れたら、普通の表示に戻る', () => {
		const i = runBarIndicator(st('stopped'), false);
		expect(i.label).toBe('収集停止');
		expect(i.tone).toBe('muted');
		expect(runBarIndicator(st('running', 'all_simulation'), false).label).toBe(
			'全PLCシミュレーション運転中'
		);
	});

	it('設定どおり運転中・停止などの失敗は無色の「状態を取得できません」のまま（古い運転中を出さない）', () => {
		for (const s of ['running', 'stopped', 'faulted', 'starting'] as const) {
			const i = runBarIndicator(st(s), true);
			expect(i.label).toBe('状態を取得できません');
			expect(i.icon).toBe('？');
			expect(i.tone).toBe('muted');
		}
	});

	it('まだ取れていなければ確認中', () => {
		expect(runBarIndicator(null, false).label).toBe('状態を確認中');
	});

	it('全 PLC シミュレーションは警告の見た目（⚠）', () => {
		const i = runBarIndicator(st('running', 'all_simulation'), false);
		expect(i.icon).toBe('⚠');
		expect(i.tone).toBe('warn');
		expect(i.label).toBe('全PLCシミュレーション運転中');
	});

	it('運転中・停止・異常停止はアイコンと文字がある（色だけに頼らない）', () => {
		for (const [s, label] of [
			['running', '設定どおり運転中'],
			['stopped', '収集停止'],
			['starting', '開始中'],
			['stopping', '停止処理中'],
			['faulted', '異常停止']
		] as const) {
			const i = runBarIndicator(st(s), false);
			expect(i.label).toBe(label);
			expect(i.icon).not.toBe('');
		}
	});

	it('異常停止の title に実行時エラーを出す', () => {
		expect(runBarIndicator(st('faulted', 'configured', 'boom'), false).title).toContain(
			'実行時エラー: boom'
		);
	});
});

describe('runBarCollectionButtons', () => {
	const base = { failed: false, isAdmin: true, busy: false };

	it('止まっている・異常停止は「運転」だけ、運転中は「停止」だけ', () => {
		expect(runBarCollectionButtons({ ...base, status: st('stopped') }).collection).toEqual({
			kind: 'start',
			label: '運転'
		});
		expect(runBarCollectionButtons({ ...base, status: st('faulted') }).collection?.label).toBe(
			'運転'
		);
		expect(runBarCollectionButtons({ ...base, status: st('running') }).collection?.label).toBe(
			'停止'
		);
		expect(
			runBarCollectionButtons({ ...base, status: st('running', 'all_simulation') }).collection
				?.label
		).toBe('停止');
	});

	it('遷移中はどちらも押せない', () => {
		for (const s of ['starting', 'stopping']) {
			const b = runBarCollectionButtons({ ...base, status: st(s) });
			expect(b.collectionDisabled).toBe(true);
		}
	});

	it('操作中は押せない', () => {
		const b = runBarCollectionButtons({ ...base, status: st('stopped'), busy: true });
		expect(b.collection?.label).toBe('運転');
		expect(b.collectionDisabled).toBe(true);
	});

	it('管理者でなければボタンなし。取得失敗・未取得でもなし', () => {
		expect(
			runBarCollectionButtons({ ...base, isAdmin: false, status: st('running') }).collection
		).toBeNull();
		expect(
			runBarCollectionButtons({ ...base, failed: true, status: st('running') }).collection
		).toBeNull();
		expect(runBarCollectionButtons({ ...base, status: null }).collection).toBeNull();
	});
});

describe('runBarServiceButton / gate 入力', () => {
	it('view が service なら「サービス停止」、それ以外は「サービス運転」', () => {
		expect(runBarServiceButton('service')).toEqual({ kind: 'stop', label: 'サービス停止' });
		expect(runBarServiceButton('desktop').label).toBe('サービス運転');
		expect(runBarServiceButton('fallback').label).toBe('サービス運転');
		expect(runBarServiceButton(undefined).label).toBe('サービス運転');
	});

	it('gate の入力は知らない view を fallback に寄せる', () => {
		const g = buildHostSwitchGateInput({
			isLocalShell: true,
			isAdmin: true,
			canOperate: undefined,
			view: 'odd',
			switching: false,
			lastConfigError: undefined,
			hasRevision: true
		});
		expect(g.view).toBe('fallback');
		expect(g.canOperate).toBe(false);
		expect(g.lastConfigError).toBeNull();
	});
});
