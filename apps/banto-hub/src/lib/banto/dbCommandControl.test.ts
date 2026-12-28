import { describe, expect, it } from 'vitest';
import {
	acceptanceView,
	addFailure,
	canResume,
	clearReported,
	reportFailureText,
	resolutionProblem,
	resourceLabel,
	resultText,
	splitRegistered,
	type CommandStatus,
	type ReportFailure,
	type Resolution
} from './dbCommandControl';

describe('DB 登録受付', () => {
	const stopped: CommandStatus = {
		enabled: false,
		autoResume: false,
		stopUnsaved: false,
		resumesAfterRecovery: false,
		unknownReplies: [],
		inFlight: 0,
		pending: 0,
		unresolved: 0,
		auditFailed: false,
		lastAuditFailureAt: null,
		slots: [],
		investigations: [],
		recent: [],
		retention: []
	};
	it('処理中・保留・調査中・監査障害が一つでもあると再開を許さない', () => {
		expect(canResume(stopped)).toBe(true);
		expect(canResume({ ...stopped, lastAuditFailureAt: '2026-12-19 00:00:00' })).toBe(true);
		for (const issue of [
			{ enabled: true },
			{ inFlight: 1 },
			{ pending: 1 },
			{ unresolved: 1 },
			{ auditFailed: true }
		]) {
			expect(canResume({ ...stopped, ...issue })).toBe(false);
		}
	});
	it('今回の保存は全項目の一致と成功監査で確認し、行の一致だけでは確定しない', () => {
		const input: Resolution = {
			resolution: 'stored',
			comparison: 'match',
			evidence: 'audit',
			transactionsEnded: true
		};
		expect(resolutionProblem('success', input)).toBe('');
		expect(resolutionProblem('unknown', input)).not.toBe('');
		expect(resolutionProblem('success', { ...input, comparison: 'unavailable' })).not.toBe('');
		expect(resolutionProblem('success', { ...input, evidence: 'database' })).not.toBe('');
	});
	it('不成立の根拠と証明不能の扱いを分ける', () => {
		const input: Resolution = {
			resolution: 'not_stored',
			comparison: 'missing',
			evidence: 'database',
			transactionsEnded: true
		};
		expect(resolutionProblem('unknown', input)).toBe('');
		expect(resolutionProblem('success', input)).not.toBe('');
		expect(resolutionProblem('unknown', { ...input, evidence: 'none' })).not.toBe('');
		expect(resolutionProblem('unknown', { ...input, comparison: 'match' })).not.toBe('');
		expect(
			resolutionProblem('unknown', {
				...input,
				resolution: 'unprovable',
				comparison: 'unavailable',
				evidence: 'none'
			})
		).toBe('');
	});
	it('取得できないときは、最後に取れた値がどれでも確認できないと見せる', () => {
		for (const s of [null, stopped, { ...stopped, enabled: true, autoResume: true }]) {
			const view = acceptanceView(s, true);
			expect(view.label).toBe('確認できません');
			expect(view.note?.alert).toBe(true);
			expect(view.note?.text).toContain('停止済みとみなして Hub を再起動しないでください');
			expect(view.stop).toBe('DB 登録受付を停止');
		}
		expect(acceptanceView(null, false)).toEqual({ label: '読込中', note: null, stop: null });
	});
	it('状態の全部の組合せで、説明を 1 つ、停止のボタンを決まった条件で出す', () => {
		const flags = [false, true];
		for (const enabled of flags)
			for (const autoResume of flags)
				for (const stopUnsaved of flags)
					for (const resumesAfterRecovery of flags)
						for (const auditFailed of flags) {
							const state = {
								enabled,
								autoResume,
								stopUnsaved,
								resumesAfterRecovery,
								auditFailed
							};
							const view = acceptanceView({ ...stopped, ...state }, false);
							const [first, alert] = stopUnsaved
								? ['停止を保存できていません。', true]
								: enabled
									? ['Hub の再起動と監査の障害の後に', false]
									: resumesAfterRecovery
										? ['監査の障害が直り、', false]
										: auditFailed
											? ['Hub が監査を書き直しています。', true]
											: autoResume
												? ['いまは停止中ですが、', false]
												: ['管理者が再開するまで', false];
							const message = JSON.stringify(state);
							expect(view.label, message).toBe(enabled ? '受付中' : '停止中');
							expect(view.note?.text.startsWith(first), message).toBe(true);
							expect(view.note?.alert, message).toBe(alert);
							expect(view.stop !== null, message).toBe(
								enabled || auditFailed || stopUnsaved || autoResume
							);
							if (!enabled && autoResume) expect(view.stop).toContain('自動で戻さない');
						}
	});
	it('受付中は自動で戻す設定を、監査の障害中は起動し直すと戻ることを添える', () => {
		const on = { ...stopped, enabled: true };
		expect(acceptanceView(on, false).note?.text).toContain('しない');
		expect(acceptanceView({ ...on, autoResume: true }, false).note?.text).toMatch(/ ・ する$/);
		const failed = { ...stopped, auditFailed: true };
		expect(acceptanceView(failed, false).note?.text).not.toContain('起動し直すと');
		expect(acceptanceView({ ...failed, autoResume: true }, false).note?.text).toContain(
			'起動し直すと受付が戻ることがあります'
		);
	});
	it('応答喪失の報告の失敗は、4xx だけを何も変えていないと言い切る', () => {
		for (const status of [401, 403, 409, 422]) {
			expect(reportFailureText(status, '理由')).toContain('この要求では何も変えていません');
			expect(reportFailureText(status, '理由')).toContain('（理由）');
		}
		for (const status of [undefined, 500, 503]) {
			const text = reportFailureText(status, '理由');
			expect(text).toContain('停止と調査の登録を確認できませんでした');
			expect(text).not.toContain('受付は停止しています');
		}
	});
	const failure = (
		sourceId: string,
		correlationId: string,
		requestId: number | null = null
	): ReportFailure => ({ sourceId, correlationId, requestId, text: '失敗' });
	it('同じ案件の失敗は置き換え、その案件の成功でだけ消す', () => {
		let list = addFailure([], failure('line_A', 'run-1'));
		list = addFailure(list, failure('line_B', 'run-1'));
		list = addFailure(list, failure('line_A', 'run-1', 5));
		expect(list).toEqual([failure('line_B', 'run-1'), failure('line_A', 'run-1', 5)]);
		const success = { sourceId: 'line_A', correlationId: 'run-1', requestId: 5 };
		expect(clearReported(list, success)).toEqual([failure('line_B', 'run-1')]);
		for (const other of [
			{ ...success, requestId: null },
			{ ...success, requestId: 6 },
			{ ...success, correlationId: 'run-2' },
			{ ...success, sourceId: 'line_C' }
		])
			expect(clearReported(list, other)).toEqual(list);
		// 失敗に要求 ID が無ければ、成功の要求 ID は問わない。
		expect(clearReported([failure('line_A', 'run-1')], success)).toEqual([]);
	});
	it('調査の一覧に同じ案件が載った失敗だけを、確認できたものにする', () => {
		const item = (sourceId: string | null, requestId: number | null) => ({
			id: 1,
			sourceId,
			requestId,
			correlationId: 'run-1',
			openedAt: '2026-12-28 00:00:00',
			result: 'unknown'
		});
		const list = [failure('line_A', 'run-1', 5)];
		expect(splitRegistered(list, [item('line_A', 5)])).toEqual({
			remaining: [],
			registered: list
		});
		for (const other of [item('line_A', null), item('line_A', 6), item(null, 5), item('x', 5)])
			expect(splitRegistered(list, [other])).toEqual({ remaining: list, registered: [] });
		expect(splitRegistered([failure('line_A', 'run-1')], [item('line_A', 9)]).remaining).toEqual(
			[]
		);
	});
	it('処理中が無いのに監査保留が残るときは、待っても片付かないと知らせる', () => {
		const stuck = { ...stopped, pending: 1 };
		for (const s of [
			stuck,
			{ ...stuck, enabled: true },
			{ ...stuck, resumesAfterRecovery: true }
		]) {
			const note = acceptanceView(s, false).note;
			expect(note?.alert).toBe(true);
			expect(note?.text).toContain('待っても片付きません');
			expect(note?.text).not.toContain('受付が戻ることがあります');
		}
		expect(acceptanceView({ ...stuck, autoResume: true }, false).note?.text).toContain(
			'再起動すると受付が戻ることがあります'
		);
		for (const s of [
			{ ...stuck, inFlight: 1 },
			{ ...stuck, auditFailed: true },
			{ ...stuck, stopUnsaved: true }
		])
			expect(acceptanceView(s, false).note?.text).not.toContain('待っても片付きません');
	});
	it('重複の中身と結果不明の応答を結果に添える', () => {
		expect(resultText({ result: 'unknown', reason: 'timeout' })).toBe('結果不明 ・ timeout');
		expect(resultText({ result: 'success', unknownReply: true })).toBe(
			'保存成功 ・ 応答は結果不明'
		);
		for (const [content, name] of [
			['match', '一致'],
			['mismatch', '相違'],
			['unverified', '確認できず']
		] as const)
			expect(resultText({ result: 'duplicate', content })).toBe('重複 ・ 中身は' + name);
	});
	it('定義の名前は、一覧に無ければその旨、一覧を読む前は番号だけ', () => {
		const rows = [{ id: 3, name: 'batch' }];
		expect(resourceLabel(3, rows)).toBe('batch');
		expect(resourceLabel(4, rows)).toBe('#4（一覧にない定義）');
		expect(resourceLabel(3, null)).toBe('#3');
	});
});
