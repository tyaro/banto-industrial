import { describe, expect, it } from 'vitest';
import {
	timingReadText,
	timingBreakdownText,
	saveView,
	timingConnectionLabel,
	timingGroupLabel,
	timingSeverity,
	timingSeverityLabel,
	timingStaleNote,
	timingView
} from './collectionTimingView';
import type { CollectSaveStatus, CollectionTimingGroup } from './hubStatus';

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

const SAVE: CollectSaveStatus = {
	queuedRows: 0,
	unsavedRows: 3,
	droppedRows: 0,
	rejectedRows: 0,
	lateThresholdMs: 1500,
	currentWaitMs: 400,
	lastSaveMs: 5,
	maxSaveMs: 20,
	lateCount: 0
};

const SPENT = { plcMs: 700, wakeMs: 40, otherMs: 22, pcStallMs: 0, runtimeStallMs: 0 };

describe('timingReadText', () => {
	it('null と古い応答は「－」', () => {
		expect(timingReadText(12)).toBe('12 ms');
		expect(timingReadText(0)).toBe('0 ms');
		expect(timingReadText(null)).toBe('－');
		expect(timingReadText(undefined)).toBe('－');
	});
});

describe('timingBreakdownText', () => {
	const late = { ...GROUP, maxLateMs: 762, maxLateBreakdown: SPENT };

	it('境界を超えたときだけ、内訳がある応答で出す', () => {
		expect(timingBreakdownText({ ...late, maxLateMs: 500 })).toBeNull();
		expect(timingBreakdownText({ ...late, maxLateMs: 501 })).not.toBeNull();
		expect(timingBreakdownText({ ...late, maxLateBreakdown: null })).toBeNull();
		expect(timingBreakdownText({ maxLateMs: 762, lateThresholdMs: 500 } as typeof late)).toBeNull();
		expect(timingBreakdownText(late)).toBe(
			'最大の遅れ 762 ms の内訳: PLC の応答待ち 700 ms、起きるのが遅れた 40 ms、そのほか 22 ms。同じ時間帯の見張り（PC と収集の処理）の遅れは最大 0 ms でした。PLC か通信の可能性があります。'
		);
	});

	it('見張りが半分以上なら PC 側の手がかりを優先する', () => {
		const text = (pcStallMs: number | null, runtimeStallMs: number) =>
			timingBreakdownText({
				...late,
				maxLateBreakdown: { ...SPENT, pcStallMs, runtimeStallMs }
			});
		expect(text(null, 0)).toMatch(
			/22 ms。PC 側の見張りは測れなかったので、PC 側かどうかは分かりません。$/
		);
		expect(text(null, 700)).toMatch(
			/収集側の見張りが 700 ms 遅れました（PC 側の見張りは測れませんでした）。収集の処理か PC 側の可能性があります。$/
		);
		expect(text(381, 0)).toContain('PC 側の見張りが 381 ms 遅れました。PC 側の可能性があります');
		expect(text(0, 700)).toContain(
			'収集側の見張りが 700 ms 遅れました（PC 側の見張りの遅れは 0 ms）。収集の処理が詰まっていた可能性'
		);
		for (const pc of [null, 0, 700]) expect(text(pc, 700)).not.toContain('止まって');
		expect(text(380, 380)).toContain('PLC か通信');
	});

	it('どちらでもなければ手がかりを出さない', () => {
		const text = timingBreakdownText({
			...late,
			maxLateBreakdown: { ...SPENT, plcMs: 380, otherMs: 342 }
		});
		expect(text).toMatch(/そのほか 342 ms。$/);
	});
});

describe('saveView', () => {
	it('収集していない・古い応答は節を出さない', () => {
		expect(saveView(null)).toBeNull();
		expect(saveView(undefined)).toBeNull();
	});

	it('保存待ちがあるだけでは知らせない', () => {
		expect(saveView(SAVE)).toMatchObject({ severity: 'ok', notice: null });
		expect(saveView({ ...SAVE, currentWaitMs: 1500 })?.severity).toBe('ok');
		expect(saveView({ ...SAVE, currentWaitMs: null })?.items[1].value).toBe('なし');
	});

	it('遅れだけは注意で、捨てた行 0 が分かる', () => {
		const now = saveView({ ...SAVE, currentWaitMs: 1501 });
		expect(now?.severity).toBe('late');
		expect(now?.notice).toBe(
			'注意: 値の保存が遅れています。今までに捨てた行・断られた行は 0 です。未確定の 3 行は、保存の完了を待っています。'
		);
		const past = saveView({ ...SAVE, lateCount: 1 });
		expect(past?.severity).toBe('late');
		expect(past?.notice).toBe(
			'注意: 値の保存が遅れたことがあります。今までに捨てた行・断られた行は 0 です。未確定の 3 行は、保存の完了を待っています。'
		);
		const settled = saveView({ ...SAVE, lateCount: 1, unsavedRows: 0, currentWaitMs: null });
		expect(settled?.notice).toMatch(/断られた行は 0 です。$/);
		for (const view of [now, past, settled]) expect(view?.notice).not.toContain('欠けていません');
	});

	it('捨てた行・断られた行は警告', () => {
		for (const save of [
			{ ...SAVE, droppedRows: 1, lateCount: 1 },
			{ ...SAVE, rejectedRows: 1 }
		]) {
			const view = saveView(save);
			expect(view?.severity).toBe('lost');
			expect(view?.notice).toContain('警告: 記録できず');
			expect(view?.notice).not.toContain('欠けていません');
		}
	});
});
