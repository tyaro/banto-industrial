/**
 * `monitorStreamView.ts` のユニットテスト（#441 のレビュー対応）。
 *
 * 守りたいこと: close `1008` で止まっている間（手動の再開待ち・ログイン
 * 状態の確認中）は、表の値を「最終受信値」、品質を「陳腐化（受信時: …）」
 * として見せ、品質「良好」をそのまま出さない。再開の直後はスナップショット
 * まで `--`、届いたら通常の表示へ戻る。通常の再接続中の表示は変えない。
 */
import { describe, expect, it } from 'vitest';
import {
	cellDisplayMode,
	createNoticeGapTracker,
	initialStreamView,
	monitorCellDisplay,
	monitorColumnLabels,
	RECHECK_FAILED_MESSAGE,
	streamStatusLine,
	streamViewReducer,
	UNVERIFIED_TITLE,
	type CellDisplayMode,
	type StreamViewEvent,
	type StreamViewState
} from './monitorStreamView';

const UNKNOWN_HALT = { kind: 'halt', reason: 'x', message: 'm' } as const;
const RECHECK = { kind: 'recheckSession', reason: 'session_revoked' } as const;

function run(events: StreamViewEvent[], from: StreamViewState = initialStreamView()) {
	return events.reduce(streamViewReducer, from);
}

describe('cellDisplayMode', () => {
	const cases: Array<[string, StreamViewState, CellDisplayMode]> = [
		['初期（未接続・最初の値の待ち）', initialStreamView(), 'awaitingSnapshot'],
		[
			'接続中・値を受けた',
			{ connected: true, backpressure: false, awaitingSnapshot: false, halt: null, rejected: null },
			'live'
		],
		[
			'接続中・最初の値の待ち',
			{ connected: true, backpressure: false, awaitingSnapshot: true, halt: null, rejected: null },
			'awaitingSnapshot'
		],
		[
			'通常の再接続中（値は受けた後）',
			{
				connected: false,
				backpressure: false,
				awaitingSnapshot: false,
				halt: null,
				rejected: null
			},
			'live'
		],
		[
			'1008 で停止（手動の再開待ち）',
			{
				connected: false,
				backpressure: false,
				awaitingSnapshot: false,
				halt: UNKNOWN_HALT,
				rejected: null
			},
			'halted'
		],
		[
			'1008 で停止（ログイン状態の確認中）',
			{
				connected: false,
				backpressure: false,
				awaitingSnapshot: false,
				halt: RECHECK,
				rejected: null
			},
			'halted'
		],
		[
			'1008 で停止・最初の値の待ちでも停止を優先',
			{
				connected: false,
				backpressure: false,
				awaitingSnapshot: true,
				halt: UNKNOWN_HALT,
				rejected: null
			},
			'halted'
		]
	];
	it.each(cases)('%s', (_label, state, mode) => {
		expect(cellDisplayMode(state)).toBe(mode);
	});
});

describe('monitorCellDisplay', () => {
	const good = { v: 42, q: 'good', unit: 'mm' };
	const bad = { v: 7, q: 'bad', unit: null };

	it.each([
		['live', good, { value: '42 mm', qualityClass: 'good', qualityLabel: '良好' }],
		['live', bad, { value: '--', qualityClass: 'bad', qualityLabel: '不良' }],
		['awaitingSnapshot', good, { value: '--', qualityClass: 'stale', qualityLabel: '陳腐化' }],
		[
			'halted',
			good,
			{ value: '42 mm', qualityClass: 'stale', qualityLabel: '陳腐化（受信時: 良好）' }
		],
		['halted', bad, { value: '--', qualityClass: 'stale', qualityLabel: '陳腐化（受信時: 不良）' }]
	] as const)('%s / 品質 %o', (mode, row, expected) => {
		expect(monitorCellDisplay(row, mode)).toEqual(expected);
	});

	describe('未確認（起動後に一度も良好値を受けていない）', () => {
		const unverified = { v: null, q: 'bad', unit: null, unverified: true };

		it('通常は「未確認」・値は --・赤ではない区分', () => {
			expect(monitorCellDisplay(unverified, 'live')).toEqual({
				value: '--',
				qualityClass: 'unverified',
				qualityLabel: '未確認',
				qualityTitle: UNVERIFIED_TITLE
			});
		});

		it('停止中は「陳腐化（受信時: 未確認）」', () => {
			expect(monitorCellDisplay(unverified, 'halted')).toEqual({
				value: '--',
				qualityClass: 'stale',
				qualityLabel: '陳腐化（受信時: 未確認）'
			});
		});

		it('スナップショット待ちは既存のまま', () => {
			expect(monitorCellDisplay(unverified, 'awaitingSnapshot')).toEqual({
				value: '--',
				qualityClass: 'stale',
				qualityLabel: '陳腐化'
			});
		});

		it('unverified が無い不良は従来どおり「不良」', () => {
			expect(monitorCellDisplay({ v: null, q: 'bad' }, 'live').qualityClass).toBe('bad');
		});
	});

	it('停止中は品質「良好」をそのまま出さない', () => {
		const cell = monitorCellDisplay(good, 'halted');
		expect(cell.qualityLabel).not.toBe('良好');
		expect(cell.qualityClass).not.toBe('good');
	});

	it('列名は停止中だけ「最終受信値」「品質（受信時）」', () => {
		expect(monitorColumnLabels('halted')).toEqual({
			value: '最終受信値',
			quality: '品質（受信時）'
		});
		expect(monitorColumnLabels('live')).toEqual({ value: '値', quality: '品質' });
		expect(monitorColumnLabels('awaitingSnapshot')).toEqual({ value: '値', quality: '品質' });
	});
});

describe('monitorCellDisplay: わざと止めている理由（#1199）', () => {
	const bad = { v: null, q: 'bad', unit: null };
	const disabled = { kind: 'disabled', title: '接続先が無効です' } as const;
	const stopped = { kind: 'stopped', title: '収集を停止しています' } as const;

	it.each([
		[disabled, '無効'],
		[stopped, '停止中']
	])('不良で理由があれば、理由のラベル・説明・落ち着いた色（%#）', (reason, label) => {
		expect(monitorCellDisplay(bad, 'live', reason)).toEqual({
			value: '--',
			qualityClass: 'inactive',
			qualityLabel: label,
			qualityTitle: reason.title
		});
	});

	it('理由が無ければ「不良」のまま', () => {
		expect(monitorCellDisplay(bad, 'live', null)).toEqual({
			value: '--',
			qualityClass: 'bad',
			qualityLabel: '不良'
		});
	});

	it('良好・陳腐化は理由があっても変えない', () => {
		expect(monitorCellDisplay({ v: 1, q: 'good' }, 'live', stopped).qualityLabel).toBe('良好');
		expect(monitorCellDisplay({ v: 1, q: 'stale' }, 'live', stopped).qualityLabel).toBe('陳腐化');
	});

	it('未確認のラベルは変えず、説明に理由を足す', () => {
		expect(monitorCellDisplay({ ...bad, unverified: true }, 'live', disabled)).toEqual({
			value: '--',
			qualityClass: 'unverified',
			qualityLabel: '未確認',
			qualityTitle: `${UNVERIFIED_TITLE}。接続先が無効です`
		});
	});

	it('止まっている間・スナップショット待ちの表示は変えない', () => {
		for (const mode of ['halted', 'awaitingSnapshot'] as const) {
			expect(monitorCellDisplay(bad, mode, stopped)).toEqual(monitorCellDisplay(bad, mode));
		}
	});
});

describe('streamViewReducer', () => {
	it('良好な値 → 未知の理由の 1008 → 停止中は最終受信値 → 手動で再開 → スナップショットで通常へ', () => {
		const row = { v: 42, q: 'good', unit: null };
		let state = run([{ type: 'connected' }, { type: 'data' }]);
		expect(monitorCellDisplay(row, cellDisplayMode(state)).qualityLabel).toBe('良好');

		state = run(
			[
				{ type: 'disconnected', code: 1008 },
				{ type: 'halted', action: UNKNOWN_HALT }
			],
			state
		);
		expect(cellDisplayMode(state)).toBe('halted');
		expect(monitorCellDisplay(row, cellDisplayMode(state))).toEqual({
			value: '42',
			qualityClass: 'stale',
			qualityLabel: '陳腐化（受信時: 良好）'
		});

		// 再開の直後（まだ繋がっていない・繋がった直後）は今の値に見せない。
		state = run([{ type: 'resumed' }], state);
		expect(cellDisplayMode(state)).toBe('awaitingSnapshot');
		state = run([{ type: 'connected' }], state);
		expect(cellDisplayMode(state)).toBe('awaitingSnapshot');

		state = run([{ type: 'data' }], state);
		expect(cellDisplayMode(state)).toBe('live');
		expect(monitorCellDisplay({ v: 43, q: 'good', unit: null }, 'live').qualityLabel).toBe('良好');
	});

	it('通常の切断では停止の表示にしない（従来どおり）', () => {
		const state = run([
			{ type: 'connected' },
			{ type: 'data' },
			{ type: 'disconnected', code: 1006 }
		]);
		expect(state.halt).toBeNull();
		expect(cellDisplayMode(state)).toBe('live');
	});

	it('1013 はバックプレッシャの表示、接続で解除', () => {
		let state = run([{ type: 'connected' }, { type: 'disconnected', code: 1013 }]);
		expect(state.backpressure).toBe(true);
		state = run([{ type: 'connected' }], state);
		expect(state.backpressure).toBe(false);
	});

	it('ログイン状態の確認が失敗したら、理由と再接続ボタンの停止へ', () => {
		const state = run([
			{ type: 'halted', action: RECHECK },
			{ type: 'recheckFailed', reason: 'session_revoked' }
		]);
		expect(state.halt).toEqual({
			kind: 'halt',
			reason: 'session_revoked',
			message: RECHECK_FAILED_MESSAGE
		});
	});

	it('購読の変更で最初の値の待ちに戻る', () => {
		const state = run([{ type: 'connected' }, { type: 'data' }, { type: 'resubscribed' }]);
		expect(cellDisplayMode(state)).toBe('awaitingSnapshot');
	});
});

describe('streamStatusLine（モニタの状態の行と同じ文言）', () => {
	it('接続中', () => {
		const line = streamStatusLine(run([{ type: 'connected' }]));
		expect(line).toMatchObject({ kind: 'connected', warning: false, resumable: false });
		expect(line.text).toBe('接続中（リアルタイム更新中）');
	});
	it('通常の再接続中は警告にしない', () => {
		const line = streamStatusLine(
			run([{ type: 'connected' }, { type: 'disconnected', code: 1006 }])
		);
		expect(line).toMatchObject({ kind: 'reconnecting', warning: false });
		expect(line.text).toContain('再接続中');
	});
	it('バックプレッシャ切断（1013）は別の文言で警告', () => {
		const line = streamStatusLine(
			run([{ type: 'connected' }, { type: 'disconnected', code: 1013 }])
		);
		expect(line).toMatchObject({ kind: 'backpressure', warning: true });
		expect(line.text).toBe('サーバーが遅い購読者として切断しました（自動再接続中…）');
	});
	it('止まっている間: halt は再開できる、recheckSession はできない', () => {
		const halted = run([
			{ type: 'disconnected', code: 1008 },
			{ type: 'halted', action: UNKNOWN_HALT }
		]);
		expect(streamStatusLine(halted)).toMatchObject({
			kind: 'halt',
			text: 'm',
			warning: true,
			resumable: true
		});
		const rechecking = run([
			{ type: 'disconnected', code: 1008 },
			{ type: 'halted', action: RECHECK }
		]);
		expect(streamStatusLine(rechecking)).toMatchObject({
			kind: 'recheckSession',
			warning: true,
			resumable: false
		});
	});
});

describe('createNoticeGapTracker', () => {
	/** 手で進める時計と、接続を始めた直後の判定。 */
	function started() {
		let time = 100;
		const t = createNoticeGapTracker(() => time);
		t.start();
		return { t, advance: (ms: number) => (time += ms) };
	}

	it('速い最初の接続は数えない（ちょうど 2 秒まで）', () => {
		const { t, advance } = started();
		advance(2000);
		expect(t.status(true)).toBe(false);
	});

	it('最初の接続が 2 秒を超えて開いたら真', () => {
		const { t, advance } = started();
		advance(2001);
		expect(t.status(true)).toBe(true);
	});

	it('開く前に失敗した後の最初の接続は真', () => {
		const { t } = started();
		expect(t.status(false)).toBe(false);
		expect(t.status(true)).toBe(true);
		expect(t.status(true)).toBe(false);
	});

	it('つながった後に切れて、またつながると 1 回だけ真（経過時間は見ない）', () => {
		const { t, advance } = started();
		t.status(true);
		advance(60_000);
		expect(t.status(false)).toBe(false);
		expect(t.status(false)).toBe(false);
		expect(t.status(true)).toBe(true);
		expect(t.status(true)).toBe(false);
	});

	it('こちらから閉じた後の速い接続は数えない。切れたまま閉じた分は次の接続で数える', () => {
		const { t, advance } = started();
		t.status(true);
		advance(60_000);
		t.start();
		expect(t.status(true)).toBe(false);
		t.status(false);
		t.start();
		expect(t.status(true)).toBe(true);
	});

	it('時間は最後に接続を始めたときから測る', () => {
		const { t, advance } = started();
		advance(60_000);
		t.start();
		expect(t.status(true)).toBe(false);
	});
});
