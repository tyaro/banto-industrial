import { describe, expect, it } from 'vitest';
import type { CollectTiming } from './collectAdmin';
import {
	collectTimingNote,
	timingRows,
	timingSeverity,
	timingSeverityLabel
} from './collectTimingView';

const TIMING: CollectTiming = {
	connectionKey: 'conn:1',
	periodMs: 1000,
	lateThresholdMs: 500,
	recorded: 10,
	lastLateMs: 1,
	maxLateMs: 2,
	overCount: 0,
	skipped: 0,
	maxLateBreakdown: null,
	lastReadMs: null,
	maxReadMs: null
};

describe('timingSeverity', () => {
	it('欠測ありは警告、遅れだけは注意', () => {
		expect(timingSeverity(TIMING)).toBe('ok');
		expect(timingSeverity({ overCount: 1, skipped: 0 })).toBe('late');
		expect(timingSeverity({ overCount: 0, skipped: 1 })).toBe('missed');
		expect(timingSeverityLabel('missed')).toContain('警告');
		expect(timingSeverityLabel('late')).toContain('注意');
	});
});

describe('collectTimingNote', () => {
	it('収集していない・読めない・0 件・件数を別の文言にする', () => {
		const notes = [
			collectTimingNote('notRunning', 0),
			collectTimingNote('unavailable', 0),
			collectTimingNote('ready', 0),
			collectTimingNote('ready', 2)
		];
		expect(new Set(notes).size).toBe(4);
		expect(notes[1]).not.toContain('0件');
	});
});

describe('timingRows', () => {
	it('グループ ID の順に並べ、名前を引けないものはキーのまま出す', () => {
		const rows = timingRows(
			{ 'grp:10': { ...TIMING, connectionKey: 'conn:9' }, 'grp:2': { ...TIMING, skipped: 1 } },
			new Map([
				['grp:2', '温度'],
				['conn:1', 'PLC1']
			])
		);
		expect(rows.map((r) => [r.connection, r.group, r.severity])).toEqual([
			['PLC1', '温度', 'missed'],
			['conn:9', 'grp:10', 'ok']
		]);
	});
});
