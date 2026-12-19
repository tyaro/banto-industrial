import { describe, expect, it } from 'vitest';
import {
	canResume,
	resolutionProblem,
	type CommandStatus,
	type Resolution
} from './dbCommandControl';

describe('DB 登録受付', () => {
	const stopped: CommandStatus = {
		enabled: false,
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
});
