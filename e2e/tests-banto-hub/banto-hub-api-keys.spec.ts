import { expect, test } from '@playwright/test';
import { ensureLoggedIn } from './banto-hub-auth';

test('追加権限なしで公開範囲のキーを発行し、平文は一度だけ表示して失効・削除する', async ({
	page
}) => {
	await page.goto('/login');
	await ensureLoggedIn(page);
	await page.goto('/api-keys?presetScopes=read');
	await expect(page.getByText(/リンクに含まれる旧方式/)).toBeVisible();
	const name = 'e2e-publication-' + Date.now();
	await page.getByPlaceholder('MES連携用').fill(name);
	const request = page.waitForRequest(
		(req) => req.url().endsWith('/api/api-keys') && req.method() === 'POST'
	);
	await page.getByRole('button', { name: '発行', exact: true }).click();
	expect((await request).postDataJSON()).toMatchObject({ name, scopes: [] });
	const row = page.getByRole('row').filter({ hasText: name });
	await expect(row).toContainText('新方式');
	await expect(row).toContainText('追加権限なし');
	await expect(page.locator('.key-value')).toBeVisible();
	await page.getByText('閉じる', { exact: true }).click();
	await expect(page.locator('.key-value')).toHaveCount(0);
	await page.reload();
	await expect(row).toBeVisible();
	await expect(page.locator('.key-value')).toHaveCount(0);
	await row.getByRole('button', { name: '失効' }).click();
	await page.getByRole('alertdialog').getByRole('button', { name: '失効させる' }).click();
	await expect(row).toContainText('失効済み');
	await row.getByRole('button', { name: '削除' }).click();
	await page.getByRole('alertdialog').getByRole('button', { name: '削除する' }).click();
	await expect(row).toHaveCount(0);
});

test('確認後に権限が変わると切替・再発行を止め、最新の内容への再確認を求める', async ({ page }) => {
	await page.goto('/login');
	await ensureLoggedIn(page);
	// DB に旧方式キーを作成せず、この画面のキー管理 API だけを差し替える。
	const key = {
		id: 42,
		mode: 'legacy',
		name: 'e2e-legacy',
		prefix: 'fixture',
		scopes: ['read'],
		createdAt: '2026-01-01 00:00:00',
		expiresAt: Date.UTC(2099, 1),
		revokedAt: null,
		lastUsedAt: null,
		trippedAt: null
	};
	const upgrades: unknown[] = [];
	let previews = 0;
	let issues = 0;
	await page.route(/\/api\/api-keys(?:\/|$)/, async (route) => {
		const request = route.request();
		if (request.url().endsWith('/42/upgrade-preview')) {
			const expectedToken = String(++previews);
			await route.fulfill({
				json: {
					...key,
					retainedScopes: [],
					expired: false,
					readGroupCount: 0,
					readGroups: [],
					writeTagCount: 1,
					writeTags: [
						{ tagId: 10, externalName: 'demo.group.tag' + expectedToken, routes: ['grpc'] }
					],
					legacyReadOnlyKeys: [],
					writeEnabled: false,
					writeTargetCheckEnabled: true,
					expectedToken
				}
			});
		} else if (request.url().endsWith('/42/upgrade')) {
			upgrades.push(request.postDataJSON());
			await route.fulfill({ status: 409, json: { kind: 'conflict', message: '変更あり' } });
		} else if (request.method() === 'POST') {
			issues++;
			await route.fulfill({ status: 400 });
		} else await route.fulfill({ json: [key] });
	});
	await page.goto('/api-keys');
	await page.getByRole('button', { name: '権限を確認' }).click();
	const dialog = page.getByRole('dialog');
	const check = dialog.getByRole('checkbox', { name: '新方式の権限と影響を確認しました' });
	const upgrade = dialog.getByRole('button', { name: 'このキーを切り替える' });
	await expect(dialog).toContainText('demo.group.tag1');
	await check.check();
	await upgrade.click();
	await expect(dialog).toContainText('demo.group.tag2');
	await expect(check).not.toBeChecked();
	await expect(upgrade).toBeDisabled();
	await check.check();
	await dialog.getByRole('button', { name: '別のキーの発行を準備' }).click();
	await expect(page.getByText('このまま発行すると無期限になります。')).toBeVisible();
	await page.getByRole('button', { name: '発行', exact: true }).click();
	await expect(dialog).toContainText('demo.group.tag3');
	await expect(check).not.toBeChecked();
	await dialog.getByRole('button', { name: 'キャンセル' }).click();
	await page.getByRole('button', { name: '発行の準備を取り消す' }).click();
	expect(issues).toBe(0);
	expect(upgrades).toEqual([{ confirm: true, expectedToken: '1' }]);
});
