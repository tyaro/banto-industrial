import { expect, test } from '@playwright/test';
import { CSRF_HEADERS, fetchAuthToken, injectAuthToken } from './banto-hub-auth';

interface Draft {
	id: number;
	name: string;
	generation: number;
	draft: { connectionId: number };
}

test('DB連携の照会を下書き保存し、再読込・編集・削除する', async ({ page }) => {
	await page.goto('/login');
	const token = await fetchAuthToken(page.request);
	await injectAuthToken(page, token);
	const headers = { ...CSRF_HEADERS, Authorization: 'Bearer ' + token };
	const name = 'e2e_draft_' + Date.now();
	const connectionName = 'pg_' + name;
	// 実 Hub に無効な接続設定だけを作る。検証・有効化は行わず、外部 DB に接続しない。
	const response = await page.request.post('/api/plc-connections', {
		headers,
		data: {
			name: connectionName,
			protocol: 'postgres',
			enabled: false,
			simulation: false,
			settings: {
				host: '127.0.0.1',
				port: 5432,
				database: name,
				username: name,
				password: 'fixture-only'
			}
		}
	});
	expect(response.ok()).toBe(true);
	expect(response.status()).not.toBe(202);
	const { id } = (await response.json()) as { id: number };
	async function findDraft() {
		const list = await page.request.get('/api/db-resources', { headers });
		expect(list.ok()).toBe(true);
		return ((await list.json()) as Draft[]).find(
			(r) => r.name === name && r.draft.connectionId === id
		);
	}
	try {
		await page.goto('/db-resources');
		await page.getByRole('button', { name: '照会を追加' }).click();
		await page.getByLabel('定義の外部名').fill(name);
		await page.getByLabel('PostgreSQL 接続').selectOption(String(id));
		await page.getByLabel('表・ビュー').fill('recipe');
		await page.getByLabel('列の外部名').fill('rpm');
		await page.getByLabel('DB 列名').fill('speed');
		const save = page.getByRole('button', { name: '下書きを保存' });
		const row = page.getByRole('row').filter({ hasText: name });
		await save.click();
		await expect(row).toContainText('public.recipe');
		await page.reload();
		await expect(row).toContainText('v1 ・ 未検証');
		await expect(row.getByRole('button', { name: '有効化', exact: true })).toBeDisabled();
		await row.getByRole('button', { name: '編集' }).click();
		await expect(page.getByLabel('DB 列名')).toHaveValue('speed');
		await page.getByLabel('表・ビュー').fill('updated_recipe');
		await page.getByLabel('DB 列名').fill('new_speed');
		await save.click();
		await expect(row).toContainText('v2 ・ 未検証');
		await page.reload();
		await expect(row).toContainText('public.updated_recipe');
		expect(await findDraft()).toMatchObject({
			draftVersion: 2,
			activeVersion: null,
			activeConnectionId: null,
			draft: { columns: [{ name: 'rpm', column: 'new_speed' }] }
		});
		page.once('dialog', (dialog) => dialog.accept());
		await row.getByRole('button', { name: '削除', exact: true }).click();
		await expect(row).toHaveCount(0);
		expect(await findDraft()).toBeUndefined();
	} finally {
		// 中断時もこの試験の接続 ID と固有の外部名が両方一致する下書きだけを先に掃除する。
		const remaining = await findDraft();
		if (remaining) {
			const deleted = await page.request.delete('/api/db-resources/' + remaining.id, {
				headers: { ...headers, 'If-Match': '"' + remaining.generation + '"' }
			});
			expect(deleted.status()).toBe(204);
		}
		const removed = await page.request.delete('/api/plc-connections/' + id, { headers });
		expect(removed.status()).toBe(204);
	}
});
