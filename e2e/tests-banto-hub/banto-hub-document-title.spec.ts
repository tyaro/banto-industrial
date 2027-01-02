/**
 * 画面ごとの題名（WCAG 2.4.2）: 画面を移ると `document.title` と SvelteKit の
 * 読み上げ（`#svelte-announcer`）が移った先の名前になる。
 */
import { expect, test, type Page } from '@playwright/test';
import { ensureLoggedIn } from './banto-hub-auth';

async function expectScreen(page: Page, title: string) {
	await expect(page).toHaveTitle(title);
	await expect(page.locator('#svelte-announcer')).toHaveText(title);
}

test('画面を移ると題名と読み上げがその画面の名前になる', async ({ page }) => {
	await page.goto('/login');
	await expect(page).toHaveTitle('ログイン - banto-hub');
	await ensureLoggedIn(page);
	await page.goto('/status');
	await expect(page).toHaveTitle('状態 - banto-hub');

	const nav = page.getByRole('banner').getByRole('navigation', { name: '主要ナビゲーション' });
	await nav.getByRole('link', { name: 'タグ' }).click();
	await expectScreen(page, 'タグ - banto-hub');

	await nav.getByRole('link', { name: '設定' }).click();
	await expectScreen(page, '外観 - 設定 - banto-hub');
	await page
		.getByRole('navigation', { name: '設定のカテゴリ' })
		.getByRole('link', { name: 'アカウント' })
		.click();
	await expectScreen(page, 'アカウント - 設定 - banto-hub');

	await page.getByRole('button', { name: 'ログアウト' }).click();
	await expectScreen(page, 'ログイン - banto-hub');
});
