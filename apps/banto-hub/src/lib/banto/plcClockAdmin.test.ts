import { describe, expect, it } from 'vitest';
import {
	clockReadResultLabel,
	clockTargetLines,
	holdSummary,
	clockSyncResultLabel,
	deviceCodeSuffix,
	formatOffset,
	isClockSyncFormDirty,
	mapClockUnavailable,
	plcTimeText,
	readingDiffText,
	resumeConfirmation,
	scheduleSummary,
	settingsToForm,
	validateClockSyncForm,
	type ClockReading,
	type ClockSyncForm,
	type ClockSyncSettings,
	type ClockSyncView
} from './plcClockAdmin';

describe('resumeConfirmation', () => {
	const view = (version: number, host: string | null): ClockSyncView => ({
		settings: { enabled: false, schedule: { kind: 'hourly', minute: 5 } },
		last: null,
		hold:
			host === null
				? null
				: {
						reason: 'r',
						since: 's',
						version,
						target: { protocol: 'slmp', settings: { host, port: 5000 } }
					}
	});
	it('確認の中身と送る版は、応答の hold だけから作る（古い引き出しの向け先 A があっても B）', () => {
		const staleProps = { protocol: 'slmp', settings: { host: '192.168.0.1' } }; // 使わない
		void staleProps;
		const got = resumeConfirmation(view(4, '192.168.0.2'));
		expect(got?.version).toBe(4);
		expect(got?.targetLines.join('\n')).toContain('192.168.0.2');
		expect(got?.targetLines.join('\n')).not.toContain('192.168.0.1');
	});
	it('保留でない・向け先が無い応答は null', () => {
		expect(resumeConfirmation(view(4, null))).toBeNull();
		const noTarget = view(4, 'x');
		delete noTarget.hold!.target;
		expect(resumeConfirmation(noTarget)).toBeNull();
	});
});

describe('保留の表示と確認の文言', () => {
	it('holdSummary は理由と時刻を並べる', () => {
		expect(
			holdSummary({ reason: '接続先が変わりました', since: 'x', version: 2 }, '2026-12-10 09:00')
		).toBe('接続先が変わりました（2026-12-10 09:00 から）');
	});

	it('clockTargetLines は在るものだけを順に出す', () => {
		expect(
			clockTargetLines('slmp', {
				host: '192.168.0.10',
				port: 5000,
				clock_method: 'handshake',
				clock_request_bit: 'M100',
				clock_error_bit: '',
				other: 1
			})
		).toEqual([
			'プロトコル: slmp',
			'ホスト: 192.168.0.10',
			'ポート: 5000',
			'時計の方式: handshake',
			'要求ビット: M100'
		]);
	});

	it('clockTargetLines は special_relay では回路の番地を出さず固定の行を出す', () => {
		expect(
			clockTargetLines('slmp', {
				host: '192.168.0.10',
				clock_method: 'special_relay',
				clock_set_words: 'D3000',
				clock_request_bit: 'M100',
				clock_done_bit: 'M101',
				clock_timeout_ms: 5000
			})
		).toEqual([
			'プロトコル: slmp',
			'ホスト: 192.168.0.10',
			'時計の方式: special_relay',
			'特殊リレー（iQ-R）: SD210〜SD216、SM210・SM211・SM213'
		]);
	});
});

describe('結果のラベル', () => {
	it.each([
		['ok', '成功'],
		['unsupported', 'この機種は非対応'],
		['rejected', 'ドライバが断った'],
		['device', '機器のエラー'],
		['verificationFailed', '確かめられなかった・合っていない'],
		['timeout', '時間切れ（時計が変わったかは不明）'],
		['circuitError', 'PLC の回路がエラーを返した'],
		['unavailable', '送っていない（未接続など）'],
		['unknown', '結果不明'],
		['notOffered', 'このドライバは時計を扱わない'],
		['busy', '実行中']
	] as const)('時計合わせ %s', (result, label) => {
		expect(clockSyncResultLabel(result)).toBe(label);
	});

	it.each([
		['ok', '読めた'],
		['unsupported', 'この機種は非対応'],
		['rejected', 'ドライバが断った'],
		['device', '機器のエラー'],
		['verificationFailed', '値が時計として不正'],
		['timeout', '時間切れ'],
		['circuitError', 'PLC の回路がエラーを返した'],
		['unavailable', '送っていない（未接続など）'],
		['unknown', '結果不明'],
		['notOffered', 'このドライバは時計を扱わない']
	] as const)('読取り %s', (result, label) => {
		expect(clockReadResultLabel(result)).toBe(label);
	});

	it.each([
		['device', 0x55, '（終了コード 0x0055）'],
		['device', 0xc051, '（終了コード 0xC051）'],
		['device', 0, '（終了コード 0x0000）'],
		['device', null, ''],
		['rejected', 0x55, ''],
		['ok', null, '']
	] as const)('終了コード %s %s', (result, code, expected) => {
		expect(deviceCodeSuffix(result, code)).toBe(expected);
	});
});

describe('formatOffset', () => {
	it.each([
		[0, '0 秒'],
		[3, '+3 秒（PLC が進んでいる）'],
		[-1, '-1 秒（PLC が遅れている）'],
		[-59, '-59 秒（PLC が遅れている）'],
		[60, '+1 分 0 秒（PLC が進んでいる）'],
		[75, '+1 分 15 秒（PLC が進んでいる）'],
		[-75, '-1 分 15 秒（PLC が遅れている）'],
		[3600, '+60 分 0 秒（PLC が進んでいる）']
	])('%s 秒', (seconds, expected) => {
		expect(formatOffset(seconds)).toBe(expected);
	});
});

describe('scheduleSummary・plcTimeText', () => {
	it('時刻表の要約', () => {
		expect(scheduleSummary({ kind: 'hourly', minute: 5 })).toBe('毎時 5 分');
		expect(scheduleSummary({ kind: 'daily', hour: 3, minute: 30 })).toBe('毎日 03:30');
		expect(scheduleSummary({ kind: 'daily', hour: 13, minute: 0 })).toBe('毎日 13:00');
	});

	it('T を空白にするだけで変換しない', () => {
		expect(plcTimeText('2026-11-07T10:00:03')).toBe('2026-11-07 10:00:03');
	});
});

describe('readingDiffText', () => {
	const base: ClockReading = {
		at: '2026-11-07T01:00:00Z',
		result: 'ok',
		code: null,
		message: '',
		plcTime: '2026-11-07T10:00:03',
		pcTime: '2026-11-07T10:00:00',
		offsetSeconds: 3
	};
	it('ok は差、それ以外はラベル（device は終了コード付き）', () => {
		expect(readingDiffText(base)).toBe('+3 秒（PLC が進んでいる）');
		expect(
			readingDiffText({
				...base,
				result: 'device',
				code: 0xc051,
				plcTime: null,
				offsetSeconds: null
			})
		).toBe('機器のエラー（終了コード 0xC051）');
		expect(
			readingDiffText({ ...base, result: 'rejected', plcTime: null, offsetSeconds: null })
		).toBe('ドライバが断った');
	});
});

describe('validateClockSyncForm', () => {
	const form = (over: Partial<ClockSyncForm>): ClockSyncForm => ({
		enabled: true,
		kind: 'daily',
		hour: 3,
		minute: 30,
		...over
	});

	it('毎日・毎時の設定を作る（毎時は時を見ない）', () => {
		expect(validateClockSyncForm(form({}))).toEqual({
			ok: true,
			settings: { enabled: true, schedule: { kind: 'daily', hour: 3, minute: 30 } }
		});
		expect(validateClockSyncForm(form({ kind: 'hourly', hour: null, enabled: false }))).toEqual({
			ok: true,
			settings: { enabled: false, schedule: { kind: 'hourly', minute: 30 } }
		});
	});

	it.each([
		[{ minute: 60 }, 'minute'],
		[{ minute: -1 }, 'minute'],
		[{ minute: 1.5 }, 'minute'],
		[{ minute: null }, 'minute'],
		[{ hour: 24 }, 'hour'],
		[{ hour: -1 }, 'hour'],
		[{ hour: null }, 'hour']
	] as const)('範囲外・未入力 %j', (over, key) => {
		const result = validateClockSyncForm(form(over));
		expect(result.ok).toBe(false);
		if (!result.ok) expect(result.errors[key]).toMatch(/整数/);
	});

	it('毎時のとき時が範囲外でもエラーにしない', () => {
		expect(validateClockSyncForm(form({ kind: 'hourly', hour: 99 })).ok).toBe(true);
	});

	it('境界値 0:00・23:59', () => {
		expect(validateClockSyncForm(form({ hour: 0, minute: 0 })).ok).toBe(true);
		expect(validateClockSyncForm(form({ hour: 23, minute: 59 })).ok).toBe(true);
	});
});

describe('isClockSyncFormDirty', () => {
	const base: ClockSyncSettings = { enabled: false, schedule: { kind: 'hourly', minute: 5 } };
	it('読み込んだ設定と同じなら dirty でない', () => {
		expect(isClockSyncFormDirty(base, settingsToForm(base))).toBe(false);
	});
	it('毎時のとき時を触っても dirty でない', () => {
		expect(isClockSyncFormDirty(base, { ...settingsToForm(base), hour: 9 })).toBe(false);
	});
	it('有効・種類・時・分の変更は dirty', () => {
		const f = settingsToForm(base);
		expect(isClockSyncFormDirty(base, { ...f, enabled: true })).toBe(true);
		expect(isClockSyncFormDirty(base, { ...f, kind: 'daily' })).toBe(true);
		expect(isClockSyncFormDirty(base, { ...f, minute: 6 })).toBe(true);
	});
	it('検証に通らない入力は dirty', () => {
		expect(isClockSyncFormDirty(base, { ...settingsToForm(base), minute: null })).toBe(true);
	});
});

describe('mapClockUnavailable', () => {
	const body = { status: 'unavailable', reason: 'x' };
	it('404 は用途で文言を分ける', () => {
		expect(mapClockUnavailable('run')(body, 404)?.message).toBe(
			'この接続は収集中の構成にありません（変更を適用してから実行してください）'
		);
		expect(mapClockUnavailable('saved')(body, 404)?.message).toBe('接続が見つかりません');
	});
	it('503 は終了中', () => {
		expect(mapClockUnavailable('run')(body, 503)?.message).toBe(
			'Hub の終了中のため実行しませんでした'
		);
	});
	it.each([
		[{ kind: 'not_found', message: 'm' }, 404],
		[{ status: 'unavailable' }, 404],
		[{ status: 'unavailable', reason: 1 }, 503],
		[body, 500],
		[null, 404],
		['text', 503]
	])('対象外は undefined %j %s', (b, status) => {
		expect(mapClockUnavailable('run')(b, status)).toBeUndefined();
	});
});
