/**
 * 積算の設定のクライアント（#1306 段 2b ②）: 三環境分岐（Tauri の invoke / REST）の
 * 宛先と本文を確かめる。
 */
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
	getTagIntegration,
	listTagIntegrations,
	updateTagIntegration,
	type TagIntegrationInput
} from './tagIntegrationAdmin';

const input: TagIntegrationInput = {
	kind: 'rate',
	ringSize: null,
	rateUnit: 'perHour',
	expectedRevision: 2
};

beforeEach(() => {
	mocks.httpRequest.mockReset().mockResolvedValue('http-result');
	mocks.invokeCommand.mockReset().mockResolvedValue('tauri-result');
});

describe('tagIntegrationAdmin（REST）', () => {
	beforeEach(() => {
		mocks.mode = 'http';
	});

	it('一覧・取得・更新が /api/tag-integration に向く', async () => {
		await listTagIntegrations();
		await getTagIntegration(7);
		await updateTagIntegration(7, input);
		expect(mocks.httpRequest.mock.calls).toEqual([
			['/api/tag-integration', { method: 'GET' }],
			['/api/tag-integration/7', { method: 'GET' }],
			['/api/tag-integration/7', { method: 'PUT', body: input }]
		]);
		expect(mocks.invokeCommand).not.toHaveBeenCalled();
	});
});

describe('tagIntegrationAdmin（Tauri）', () => {
	beforeEach(() => {
		mocks.mode = 'tauri';
	});

	it('一覧・取得・更新が tag_integration_* コマンドに向く', async () => {
		await listTagIntegrations();
		await getTagIntegration(7);
		await updateTagIntegration(7, input);
		expect(mocks.invokeCommand.mock.calls).toEqual([
			['tag_integration_list'],
			['tag_integration_get', { tagId: 7 }],
			['tag_integration_update', { tagId: 7, input }]
		]);
		expect(mocks.httpRequest).not.toHaveBeenCalled();
	});
});
