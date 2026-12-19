import { expect, test } from '@playwright/test';
import { ensureLoggedIn } from './banto-hub-auth';

test('DB連携の下書きを検証・有効化し、その版の専用キーを発行して失効する', async ({ page }) => {
	await page.goto('/login');
	await ensureLoggedIn(page);
	// 他の試験と共有する Hub の接続・キーを変更しない。
	await page.route('**/api/plc-connections', (route) =>
		route.fulfill({
			json: [
				{
					id: 9,
					name: '試験用PG',
					enabled: true,
					protocol: 'postgres',
					simulation: false,
					settings: {}
				}
			]
		})
	);
	const resource = {
		id: 41,
		name: 'recipes',
		kind: 'dataset',
		generation: 1,
		draftVersion: 1,
		validated: false,
		activeVersion: null as number | null,
		activeConnectionId: null as number | null,
		contractVersion: null as string | null,
		draft: null as unknown
	};
	const matches: string[] = [];
	await page.route('**/api/db-resources**', async (route) => {
		const req = route.request();
		if (req.method() === 'GET') return route.fulfill({ json: resource.draft ? [resource] : [] });
		if (req.url().endsWith('/db-resources')) {
			const body = req.postDataJSON();
			expect(body).toMatchObject({
				name: 'recipes',
				kind: 'dataset',
				definition: {
					connectionId: 9,
					schema: 'public',
					table: 'recipe',
					allowInsecureLoopback: false,
					columns: [{ name: 'rpm', column: 'speed', role: 'output', dataType: 'int32' }]
				}
			});
			resource.draft = body.definition;
		} else {
			matches.push(req.headers()['if-match']);
			resource.generation++;
			if (req.url().endsWith('/41/validate')) resource.validated = true;
			if (req.url().endsWith('/41/activate')) {
				resource.activeVersion = 1;
				resource.activeConnectionId = 9;
				resource.contractVersion = 'v1';
			}
		}
		return route.fulfill({ json: resource });
	});
	const key = {
		id: 25,
		name: '製造ライン',
		expiresAt: '2099-07-01T00:00:00Z',
		revoked: false,
		grants: [{ resourceId: 41, contractVersion: 'v1', operations: ['rows'] }]
	};
	let issued = false;
	await page.route('**/api/db-keys**', async (route) => {
		const req = route.request();
		if (req.method() === 'POST') {
			expect(req.postDataJSON()).toMatchObject({ name: key.name, grants: key.grants });
			issued = true;
			return route.fulfill({ status: 201, json: { secret: 'test-only-once', key } });
		}
		if (req.method() === 'DELETE') {
			expect(req.url()).toMatch(/db-keys\/25$/);
			key.revoked = true;
			return route.fulfill({ status: 204 });
		}
		return route.fulfill({ json: issued ? [key] : [] });
	});
	await page.goto('/db-resources');
	const click = (name: string) => page.getByRole('button', { name, exact: true }).click();
	await click('バッチ登録を追加');
	await expect(page.getByText(/下書きを保存すると/)).toBeVisible();
	await click('キャンセル');
	await click('照会を追加');
	await page.getByLabel('定義の外部名').fill('recipes');
	await page.getByLabel('PostgreSQL 接続').selectOption({ label: '試験用PG' });
	await page.getByLabel('表・ビュー').fill('recipe');
	await page.getByLabel('列の外部名').fill('rpm');
	await page.getByLabel('DB 列名').fill('speed');
	await click('引数を追加');
	await page.getByRole('button', { name: '列を削除' }).last().click();
	await click('下書きを保存');
	await expect(page.getByRole('button', { name: '有効化', exact: true })).toBeDisabled();
	await click('検証');
	page.once('dialog', (dialog) => dialog.accept());
	await click('有効化');
	await page.getByLabel('行取得').check();
	expect(matches).toEqual(['"1"', '"2"']);
	await page.getByLabel('用途名').fill(key.name);
	await page.getByLabel('有効期限（この端末の時刻）').fill('2099-07-01T00:00');
	await click('専用キーを発行');
	const secret = page.getByText('test-only-once');
	await expect(secret).toBeVisible();
	await page.reload();
	const row = page.getByRole('row').filter({ hasText: key.name });
	await expect(row).toBeVisible();
	await expect(secret).toHaveCount(0);
	page.once('dialog', (dialog) => dialog.accept());
	await row.getByRole('button', { name: '失効' }).click();
	await expect(row).toContainText('失効済み');
	expect(key.revoked).toBe(true);
});
