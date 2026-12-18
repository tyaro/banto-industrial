import { beforeEach, describe, expect, it, vi } from 'vitest';
import { trendNotes } from './trendNotes';

const mocks = vi.hoisted(() => ({ mode: 'http', httpRequest: vi.fn(), invokeCommand: vi.fn() }));
vi.mock('./setup', () => ({ getBantoMode: () => mocks.mode }));
vi.mock('./tagRegistryAdmin', () => ({
	httpRequest: mocks.httpRequest,
	invokeCommand: mocks.invokeCommand
}));

const id = 'note/1';
const query = { fromMs: 1, toMs: 300, tagIds: [1, 3], includeVoided: true };
const create = {
	requestId: '3eba7717-4800-44ba-8060-041397429781',
	timeMs: 5,
	endMs: 10,
	tagId: 3,
	value: 1.2,
	text: '試料採取'
};
const edit = { requestId: '3eba7717-4800-44ba-8060-041397429782', baseRevision: 1, text: '訂正' };
const cancel = { requestId: '3eba7717-4800-44ba-8060-041397429783', baseRevision: 2 };

async function callAll() {
	await trendNotes.list(query);
	await trendNotes.create(create);
	await trendNotes.edit(id, edit);
	await trendNotes.void(id, cancel);
	await trendNotes.history(id);
}

describe('トレンドのメモの通信', () => {
	beforeEach(() => vi.clearAllMocks());
	it('REST は期間とタグを本文で送り、操作の id と版を保つ', async () => {
		mocks.mode = 'http';
		await callAll();
		expect(mocks.invokeCommand).not.toHaveBeenCalled();
		expect(mocks.httpRequest.mock.calls).toEqual([
			['/api/trend-notes/query', { method: 'POST', body: query }],
			['/api/trend-notes', { method: 'POST', body: create }],
			['/api/trend-notes/note%2F1', { method: 'PUT', body: edit }],
			['/api/trend-notes/note%2F1/void', { method: 'POST', body: cancel }],
			['/api/trend-notes/note%2F1/history', { method: 'GET' }]
		]);
	});
	it('デスクトップでは同じ操作を Tauri コマンドに渡す', async () => {
		mocks.mode = 'tauri';
		await callAll();
		expect(mocks.httpRequest).not.toHaveBeenCalled();
		expect(mocks.invokeCommand.mock.calls).toEqual([
			['trend_notes_list', { query }],
			['trend_notes_create', { input: create }],
			['trend_notes_edit', { id, input: edit }],
			['trend_notes_void', { id, input: cancel }],
			['trend_notes_history', { id }]
		]);
	});
});
