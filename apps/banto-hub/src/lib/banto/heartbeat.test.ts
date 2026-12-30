import { describe, expect, it } from 'vitest';
import {
	currentElapsedSeconds,
	reduceHeartbeatSection,
	staleNoteText,
	type HeartbeatSection,
	effectiveWriteKind,
	elapsedText,
	heartbeatAuditLabel,
	targetLabel,
	timeText,
	writeKindWillReset,
	writerText
} from './heartbeat';

describe('書込みの種類と、種類で書けないタグ', () => {
	it('書けないと分かるときだけ通常に揃える', () => {
		expect(effectiveWriteKind(true, 'heartbeat')).toBe('normal');
		expect(effectiveWriteKind(false, 'heartbeat')).toBe('heartbeat');
		expect(effectiveWriteKind(false, 'normal')).toBe('normal');
	});
	it('生存信号のまま書けないタグになったときだけ注記する', () => {
		expect(writeKindWillReset(true, 'heartbeat')).toBe(true);
		expect(writeKindWillReset(false, 'heartbeat')).toBe(false);
		expect(writeKindWillReset(true, 'normal')).toBe(false);
	});
});

describe('監査の行', () => {
	it('heartbeat 以外は null', () => {
		expect(heartbeatAuditLabel('write', null)).toBeNull();
	});
	it('節目の理由を添える', () => {
		expect(heartbeatAuditLabel('heartbeat', '{"reason":"first"}')).toBe('生存信号（最初）');
		expect(heartbeatAuditLabel('heartbeat', '{"reason":"recovered"}')).toBe('生存信号（回復）');
		expect(heartbeatAuditLabel('heartbeat', '{"reason":"writer_changed"}')).toBe(
			'生存信号（書き手の変化）'
		);
		expect(
			heartbeatAuditLabel('heartbeat', '{"reason":"first","target_changed":true,"target":"plc"}')
		).toBe('生存信号（最初・書込み先の変化）');
		expect(heartbeatAuditLabel('heartbeat', '{"reason":"recovered,writer_changed"}')).toBe(
			'生存信号（回復・書き手の変化）'
		);
		expect(heartbeatAuditLabel('heartbeat', '{"reason":"recovered,x,writer_changed"}')).toBe(
			'生存信号（回復・書き手の変化）'
		);
	});
	it('理由が無い・読めない・未知のときは生存信号だけ', () => {
		expect(heartbeatAuditLabel('heartbeat', null)).toBe('生存信号');
		expect(heartbeatAuditLabel('heartbeat', 'not json')).toBe('生存信号');
		expect(heartbeatAuditLabel('heartbeat', '{"reason":"x"}')).toBe('生存信号');
		expect(heartbeatAuditLabel('heartbeat', '{"reason":"target_changed"}')).toBe('生存信号');
	});
});

describe('状態の表示', () => {
	it('書込み先・書き手・経過', () => {
		expect(targetLabel('plc')).toBe('実機');
		expect(targetLabel('simulator')).toBe('模擬');
		expect(targetLabel(null)).toBe('—');
		expect(writerText({ apiKeyId: 1, name: 'plc-link', prefix: 'bh_ab12' })).toBe(
			'plc-link（bh_ab12）'
		);
		expect(writerText(null)).toBe('—');
		expect(timeText(null)).toBe('—');
		expect(timeText('bogus')).toBe('bogus');
		expect(timeText('2026-12-11T01:02:03Z')).not.toBe('2026-12-11T01:02:03Z');
		expect(elapsedText(null)).toBe('—');
		expect(elapsedText(3.7)).toBe('3 秒前');
		expect(elapsedText(125)).toBe('2 分 5 秒前');
		expect(elapsedText(3720)).toBe('1 時間 2 分前');
	});
});

describe('生存信号の節の状態', () => {
	const ok = (at: number) => ({
		type: 'ok' as const,
		rows: [],
		fetchedAtMs: at,
		fetchedAtWall: Date.UTC(2026, 11, 11, 1, 2, 3)
	});

	it('最初の失敗はエラー、再試行の成功で取得済みへ', () => {
		let s: HeartbeatSection = { kind: 'loading' };
		s = reduceHeartbeatSection(s, { type: 'fail', message: 'boom' });
		expect(s).toEqual({ kind: 'error', message: 'boom' });
		s = reduceHeartbeatSection(s, ok(10));
		expect(s.kind).toBe('loaded');
	});

	it('取得済みの後の失敗は行を保ち注記を持ち、成功で消える', () => {
		let s: HeartbeatSection = reduceHeartbeatSection({ kind: 'loading' }, ok(10));
		s = reduceHeartbeatSection(s, { type: 'fail', message: 'down' });
		expect(s.kind).toBe('loaded');
		if (s.kind === 'loaded') {
			expect(s.refreshError).toBe('down');
			expect(s.fetchedAtMs).toBe(10);
			expect(staleNoteText(s.fetchedAtWall)).toContain('前回の取得');
		}
		s = reduceHeartbeatSection(s, ok(20));
		expect(s.kind === 'loaded' && s.refreshError).toBe(null);
	});

	it('経過は時間とともに進み、null は「—」のまま', () => {
		expect(currentElapsedSeconds(1, 1000, 1000)).toBe(1);
		expect(elapsedText(currentElapsedSeconds(1, 1000, 6000))).toBe('6 秒前');
		expect(currentElapsedSeconds(1, 1000, 500)).toBe(1);
		expect(elapsedText(currentElapsedSeconds(null, 1000, 6000))).toBe('—');
	});
});
