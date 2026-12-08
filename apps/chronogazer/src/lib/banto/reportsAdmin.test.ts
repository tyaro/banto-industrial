/** 帳票の定義のクライアント（#1232 段 1b）: 三環境分岐の宛先と本文を確かめる。 */
import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
	mode: 'http' as 'http' | 'tauri',
	httpRequest: vi.fn(),
	invokeCommand: vi.fn()
}));

vi.mock('./setup', () => ({ getBantoMode: () => mocks.mode }));
vi.mock('./tagRegistryAdmin', () => ({
	httpRequest: mocks.httpRequest,
	invokeCommand: mocks.invokeCommand
}));

import {
	createReport,
	deleteReport,
	duplicateReport,
	getReport,
	listReports,
	updateReport,
	type ReportInput
} from './reportsAdmin';

const input: ReportInput = {
	name: '日報',
	kind: 'daily',
	stampLabels: ['承認'],
	pages: [{ items: [{ tagId: 1, aggregation: 'average' }] }],
	expectedRevision: 3
};

beforeEach(() => {
	mocks.httpRequest.mockReset().mockResolvedValue('http-result');
	mocks.invokeCommand.mockReset().mockResolvedValue('tauri-result');
});

describe('reportsAdmin（REST）', () => {
	beforeEach(() => {
		mocks.mode = 'http';
	});

	it('6 つの操作が /api/reports に向く', async () => {
		await listReports();
		await getReport(7);
		await createReport(input);
		await updateReport(7, input);
		await deleteReport(7);
		await duplicateReport(7, '日報（写し）');
		expect(mocks.httpRequest.mock.calls).toEqual([
			['/api/reports', { method: 'GET' }],
			['/api/reports/7', { method: 'GET' }],
			['/api/reports', { method: 'POST', body: input }],
			['/api/reports/7', { method: 'PUT', body: input }],
			['/api/reports/7', { method: 'DELETE', expectNoContent: true }],
			['/api/reports/7/duplicate', { method: 'POST', body: { name: '日報（写し）' } }]
		]);
		expect(mocks.invokeCommand).not.toHaveBeenCalled();
	});
});

describe('reportsAdmin（Tauri）', () => {
	beforeEach(() => {
		mocks.mode = 'tauri';
	});

	it('6 つの操作が reports_* コマンドに向く', async () => {
		await listReports();
		await getReport(7);
		await createReport(input);
		await updateReport(7, input);
		await deleteReport(7);
		await duplicateReport(7, '写し');
		expect(mocks.invokeCommand.mock.calls).toEqual([
			['reports_list'],
			['reports_get', { id: 7 }],
			['reports_create', { input }],
			['reports_update', { id: 7, input }],
			['reports_delete', { id: 7 }],
			['reports_duplicate', { id: 7, input: { name: '写し' } }]
		]);
		expect(mocks.httpRequest).not.toHaveBeenCalled();
	});
});
