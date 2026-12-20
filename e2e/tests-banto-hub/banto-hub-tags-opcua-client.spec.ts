// #678 条件 1・5 の管理画面。収集開始・外部通信は行わず、登録後に一覧と REST を再読する。
import { expect, test } from '@playwright/test';
import { CSRF_HEADERS, fetchAuthToken, groupNodeByName, injectAuthToken } from './banto-hub-auth';
import { cleanupFixtures } from './banto-hub-fixture-cleanup';

const connection = 'e2e-opcua-client';
const group = 'e2e-opcua-client-group';
const endpointUrl = 'opc.tcp://127.0.0.1:4840/e2e';
const tags = [
	{ name: 'e2e-ua-speed', address: 'nsu=urn:example:plant;s=Line1.Speed', dataType: 'f32' },
	{ name: 'e2e-ua-running', address: 'ns=2;i=1001', dataType: 'bit' }
];

test('OPC UA クライアントの平文・匿名の注意と NodeId の手入力（#678）', async ({ page }) => {
	await page.goto('/login');
	const token = await fetchAuthToken(page.request);
	await injectAuthToken(page, token);
	const headers = { ...CSRF_HEADERS, Authorization: `Bearer ${token}` };
	const cleanup = () =>
		cleanupFixtures(page.request, headers, {
			connectionNames: [connection],
			groupNames: [group]
		});
	await cleanup();
	try {
		await page.goto('/tags');
		await page.getByRole('button', { name: 'PLC接続を追加', exact: true }).click();
		const wizard = page.getByRole('dialog', { name: '新規作成', exact: true });
		await wizard.locator('#connection-name').fill(connection);
		const next = wizard.getByRole('button', { name: '次へ', exact: true });
		await next.click();
		await wizard.getByLabel('プロトコル').selectOption('opcua');
		const notice = wizard.getByTestId('driver-notice');
		await expect(notice).toBeVisible();
		await expect(notice).toContainText('匿名');
		await expect(notice).toContainText('平文');
		await wizard.getByLabel('エンドポイント URL').fill(endpointUrl);
		await wizard.getByRole('checkbox', { name: 'シミュレーションモード' }).check();
		await next.click();
		const created = page.waitForResponse(
			(r) => new URL(r.url()).pathname === '/api/plc-connections' && r.request().method() === 'POST'
		);
		await wizard.getByRole('button', { name: '作成', exact: true }).click();
		expect((await created).status()).toBe(200);
		await expect(wizard).toBeHidden();
		const connections = await page.request.get('/api/plc-connections', { headers });
		expect(connections.ok()).toBe(true);
		const saved = ((await connections.json()) as { name: string; id: number }[]).find(
			(c) => c.name === connection
		);
		if (!saved) throw new Error('保存した OPC UA 接続がありません');
		expect(saved).toMatchObject({ protocol: 'opcua', simulation: true, settings: { endpointUrl } });

		// 接続とタグを結ぶ収集グループだけを REST で用意する。
		const result = await page.request.post('/api/collection-groups', {
			headers,
			data: { name: group, plcConnectionId: saved.id, periodMs: 1000, enabled: true }
		});
		expect(result.status()).toBe(200);
		const { id } = (await result.json()) as { id: number };
		await page.goto('/tags');
		await groupNodeByName(page, group).click();
		for (const tag of tags) {
			await page.getByRole('button', { name: 'タグを追加' }).click();
			const drawer = page.getByRole('complementary', { name: '新規作成' });
			await drawer.getByLabel('名前').fill(tag.name);
			await drawer.getByLabel('データ型').selectOption(tag.dataType);
			await drawer.getByLabel('アドレス').fill(tag.address);
			await drawer.getByRole('button', { name: '保存して閉じる' }).click();
			await expect(drawer).toBeHidden();
			await expect(page.getByRole('gridcell', { name: tag.name, exact: true })).toBeVisible();
		}

		await page.reload();
		await groupNodeByName(page, group).click();
		const catalog = await page.request.get('/api/tags', { headers });
		expect(catalog.ok()).toBe(true);
		const stored = ((await catalog.json()) as { collectionGroupId: number }[]).filter(
			(t) => t.collectionGroupId === id
		);
		expect(stored).toHaveLength(tags.length);
		for (const tag of tags) {
			expect(stored).toContainEqual(expect.objectContaining(tag));
			await expect(
				page.getByRole('gridcell', { name: tag.address, exact: true }).first()
			).toBeVisible();
		}
	} finally {
		await cleanup();
	}
});
