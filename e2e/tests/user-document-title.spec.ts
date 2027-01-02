/**
 * 画面ごとの題名（WCAG 2.4.2）: 画面を移ると `document.title` と SvelteKit の
 * 読み上げ（`#svelte-announcer`）が移った先の名前になる。
 *
 * ファイル名: 管理者アカウントは `smoke.spec.ts` と同じものを使うので、辞書順でそれより後。
 */
import { expect, test, type Page } from '@playwright/test';
import { E2E_ADMIN } from '../first-admin';

async function expectScreen(page: Page, title: string) {
	await expect(page).toHaveTitle(title);
	await expect(page.locator('#svelte-announcer')).toHaveText(title);
}

test('画面を移ると題名と読み上げがその画面の名前になる', async ({ page }) => {
	await page.goto('/login');
	await expect(page).toHaveTitle('ログイン - ChronoGazer');
	await page.getByLabel('ユーザー名').fill(E2E_ADMIN.username);
	await page.getByLabel('パスワード').fill(E2E_ADMIN.password);
	await page.getByRole('button', { name: 'ログイン', exact: true }).click();
	await expectScreen(page, '監視 - ChronoGazer');

	const nav = page.getByRole('banner').getByRole('navigation', { name: '主要ナビゲーション' });
	await nav.getByRole('link', { name: 'イベント' }).click();
	await expectScreen(page, 'イベント - ChronoGazer');

	await nav.getByRole('link', { name: '設定' }).click();
	await expectScreen(page, '外観 - 設定 - ChronoGazer');
	await page
		.getByRole('navigation', { name: '設定のカテゴリ' })
		.getByRole('link', { name: 'アカウント' })
		.click();
	await expectScreen(page, 'アカウント - 設定 - ChronoGazer');

	await page.getByRole('button', { name: 'ログアウト' }).click();
	await expectScreen(page, 'ログイン - ChronoGazer');
});
