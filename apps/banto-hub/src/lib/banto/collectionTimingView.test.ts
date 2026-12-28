import { describe, expect, it } from 'vitest';
import {
	timingConnectionLabel,
	timingGroupLabel,
	timingSeverity,
	timingSeverityLabel,
	timingStaleNote,
	timingView
} from './collectionTimingView';
import type { CollectionTimingGroup } from './hubStatus';

const GROUP: CollectionTimingGroup = {
	groupId: 3,
	groupName: '温度',
	connectionId: 1,
	connectionName: 'PLC1',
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

describe('timingView', () => {
	it('読み込み中・読めない・収集していない・0 件・表を分ける', () => {
		expect(timingView(null, false)).toBe('loading');
		expect(timingView(null, true)).toBe('unreadable');
		expect(timingView({ running: false, groups: [], save: null }, false)).toBe('notRunning');
		expect(timingView({ running: true, groups: [], save: null }, false)).toBe('empty');
		expect(timingView({ running: true, groups: [GROUP], save: null }, false)).toBe('rows');
	});

	it('読めた後の失敗は前の値を出し、いつの値かを添える', () => {
		expect(timingView({ running: true, groups: [GROUP], save: null }, true)).toBe('rows');
		expect(timingStaleNote(0)).toContain(new Date(0).toLocaleString('ja-JP'));
		expect(timingStaleNote(0)).toContain('最新ではありません');
	});
});

describe('timingSeverity', () => {
	it('欠測ありは警告、遅れだけは注意', () => {
		expect(timingSeverity(GROUP)).toBe('ok');
		expect(timingSeverity({ overCount: 1, skipped: 0 })).toBe('late');
		expect(timingSeverity({ overCount: 0, skipped: 1 })).toBe('missed');
		expect(timingSeverity({ overCount: 5, skipped: 1 })).toBe('missed');
		expect(timingSeverityLabel('missed')).toContain('警告');
		expect(timingSeverityLabel('late')).toContain('注意');
	});
});

describe('名前の表示', () => {
	it('名前が null のときは番号で出す', () => {
		expect(timingGroupLabel(GROUP)).toBe('温度');
		expect(timingGroupLabel({ groupId: 3, groupName: null })).toBe('グループ #3（登録なし）');
		expect(timingConnectionLabel(GROUP)).toBe('PLC1');
		expect(timingConnectionLabel({ connectionId: 2, connectionName: null })).toBe(
			'接続 #2（登録なし）'
		);
	});
});
