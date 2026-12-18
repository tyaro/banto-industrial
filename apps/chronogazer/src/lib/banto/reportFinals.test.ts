import { describe, it, expect, vi } from 'vitest';
import { listFinals, getFinal, getFinalStatus, completeReport } from './reportFinals';

const api = vi.hoisted(() => ({ mode: 'http', httpRequest: vi.fn(), invokeCommand: vi.fn() }));
vi.mock('./setup', () => ({ getBantoMode: () => api.mode }));
vi.mock('./tagRegistryAdmin', () => ({
	httpRequest: api.httpRequest,
	invokeCommand: api.invokeCommand
}));

const target = { reportId: 7, kind: 'monthly' as const, period: '2026-11' };
const filter = { reportId: 7, offset: 0, limit: 21 };
const request = {
	...target,
	expectedRevision: 1,
	expectedDefinitionRevision: 4,
	reason: '点検',
	acceptMissing: true,
	confirmationId: 'confirmed'
};
describe('帳票の完成版', () => {
	it('REST は期間と版を区別し、理由と確認済みの版を渡す', async () => {
		api.mode = 'http';
		await listFinals();
		await listFinals(filter);
		await getFinal(target, 1);
		await getFinalStatus(target);
		await completeReport(request);
		expect(api.httpRequest.mock.calls).toEqual([
			['/api/report-finals', { method: 'GET' }],
			['/api/report-finals?reportId=7&offset=0&limit=21', { method: 'GET' }],
			['/api/report-finals/7/monthly/2026-11/1', { method: 'GET' }],
			['/api/report-finals/7/monthly/2026-11/status', { method: 'GET' }],
			['/api/report-finals', { method: 'POST', body: request }]
		]);
	});
	it('デスクトップも同じ入力で版の取得・確認・作り直しを呼ぶ', async () => {
		api.mode = 'tauri';
		await listFinals(filter);
		await getFinal(target, 1);
		await getFinalStatus(target);
		await completeReport(request);
		expect(api.invokeCommand.mock.calls).toEqual([
			['reports_finals_list', { filter }],
			['reports_final_get', { target, revision: 1 }],
			['reports_final_status', { target }],
			['reports_complete', { request }]
		]);
	});
});
