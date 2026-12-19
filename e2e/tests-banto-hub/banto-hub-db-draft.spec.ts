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
		await expect(row).toContainText('照会 API 非公開');
		await expect(row.getByRole('button', { name: '有効化', exact: true })).toBeDisabled();
		await row.getByRole('button', { name: '編集' }).click();
		await expect(page.getByLabel('DB 列名')).toHaveValue('speed');
		await page.getByLabel('表・ビュー').fill('updated_recipe');
		await page.getByLabel('DB 列名').fill('new_speed');
		await page.getByLabel('照会の用途').selectOption('zeroOrOne');
		await expect(save).toBeDisabled();
		await expect(
			page.getByText('レシピ番号と照合する引数を1列だけ指定してください。')
		).toBeVisible();
		await page.getByRole('button', { name: '引数を追加' }).click();
		await expect(page.getByRole('button', { name: '引数を追加' })).toBeDisabled();
		await page.getByLabel('列の外部名').last().fill('number');
		await page.getByLabel('DB 列名').last().fill('recipe_no');
		await expect(page.getByLabel('NULL 可').last()).toBeDisabled();
		await save.click();
		await expect(row).toContainText('v2 ・ 未検証');
		await page.reload();
		await expect(row).toContainText('public.updated_recipe');
		await expect(row).toContainText('レシピ照会');
		expect(await findDraft()).toMatchObject({
			draftVersion: 2,
			activeVersion: null,
			activeConnectionId: null,
			draft: {
				mode: 'zeroOrOne',
				columns: [
					{ name: 'rpm', column: 'new_speed' },
					{
						name: 'number',
						column: 'recipe_no',
						role: 'argument',
						dataType: 'int32',
						nullable: false
					}
				]
			}
		});
		await row.getByRole('button', { name: '編集' }).click();
		await expect(page.getByLabel('照会の用途')).toHaveValue('zeroOrOne');
		await page.getByLabel('照会の用途').selectOption('page');
		await expect(save).toBeDisabled();
		await page.getByLabel('1ページの上限（件）').fill('40');
		await page.getByLabel('行キー 1').selectOption('rpm');
		await page.getByRole('button', { name: '絞り込み列を追加' }).click();
		await page.getByLabel('絞り込み列 1').selectOption('rpm');
		await page.getByLabel('以上', { exact: true }).check();
		await page.getByLabel('並べる列 1').selectOption('rpm');
		await page.getByLabel('方向').selectOption('desc');
		await save.click();
		await expect(row).toContainText('v3 ・ 未検証');
		await page.reload();
		await expect(row).toContainText('一覧照会');
		expect(await findDraft()).toMatchObject({
			draftVersion: 3,
			activeVersion: null,
			draft: {
				mode: 'page',
				page: {
					key: ['rpm'],
					filters: [{ column: 'rpm', ops: ['gte'] }],
					sorts: [[{ column: 'rpm', direction: 'desc' }]],
					maxPageSize: 40
				}
			}
		});
		await row.getByRole('button', { name: '編集' }).click();
		await expect(page.getByLabel('照会の用途')).toHaveValue('page');
		await expect(page.getByLabel('1ページの上限（件）')).toHaveValue('40');
		await expect(page.getByLabel('行キー 1')).toHaveValue('rpm');
		await expect(page.getByLabel('以上', { exact: true })).toBeChecked();
		await expect(page.getByLabel('方向')).toHaveValue('desc');
		await page.getByRole('button', { name: 'キャンセル', exact: true }).click();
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
