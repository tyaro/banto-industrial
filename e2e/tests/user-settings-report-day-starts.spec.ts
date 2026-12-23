/**
 * #1628 帳票の 1 日の始まりの設定（`/settings/reports`）。管理者の追加 → 時刻の変更 →
 * 取り消しと、閲覧者は読むだけであることを固定する。最後に行を消すので、後のスペックの
 * 帳票は 00:00 のまま。ファイル名は `smoke.spec.ts`（管理者アカウントを作る）より後。
 */
import { expect, test, type Page } from '@playwright/test';

const ADMIN_USERNAME = 'e2e-admin';
const ADMIN_PASSWORD = 'E2eAdminPass1';
const VIEWER_USERNAME = 'e2e-day-start-viewer';
const VIEWER_PASSWORD = 'E2eViewerPass1';

async function login(page: Page, username: string, password: string): Promise<void> {
	await page.goto('/login');
	await page.getByLabel('ユーザー名').fill(username);
	await page.getByLabel('パスワード').fill(password);
	await page.getByRole('button', { name: 'ログイン' }).click();
	await expect(page).toHaveURL(/\/monitor$/);
}

test('帳票の 1 日の始まり: 管理者は追加・変更・取り消し、閲覧者は読むだけ', async ({
	page,
	browser
}) => {
	await login(page, ADMIN_USERNAME, ADMIN_PASSWORD);

	await page.goto('/users');
	const createForm = page.locator('section.create');
	await createForm.getByLabel('ユーザー名').fill(VIEWER_USERNAME);
	await createForm.getByLabel('パスワード（8文字以上）').fill(VIEWER_PASSWORD);
	await createForm.getByLabel('表示名').fill('E2E締め時刻閲覧者');
	await createForm.getByLabel('ロール').selectOption('viewer');
	await createForm.getByRole('button', { name: '作成' }).click();
	await expect(page.locator('section.list').getByText(VIEWER_USERNAME).first()).toBeVisible();

	await page.goto('/settings');
	await page
		.getByRole('navigation', { name: '設定のカテゴリ' })
		.getByRole('link', { name: '帳票' })
		.click();
	const section = page.getByRole('region', { name: '帳票の 1 日の始まり' });
	await expect(section.getByText('設定はありません。どの日も 00:00 です。')).toBeVisible();

	const date = section.getByRole('textbox', { name: '適用開始日' });
	await expect(date).toHaveValue(/^\d{4}-\d{2}-\d{2}$/);
	const applyFrom = await date.inputValue();
	const time = section.getByRole('combobox', { name: '時刻' });
	await time.fill('08:30');
	await time.press('Tab');
	await expect(section.getByText(/の日報は .+ 00:00〜.+ 08:30 になります/)).toBeVisible();
	await section.getByRole('button', { name: '追加する' }).click();
	const row = section.getByRole('row').filter({ hasText: applyFrom });
	await expect(row).toContainText('08:30');
	await expect(row).toContainText(ADMIN_USERNAME);

	await section.getByRole('button', { name: `${applyFrom} の時刻を変更` }).click();
	await time.fill('09:00');
	await time.press('Tab');
	await section.getByRole('button', { name: '時刻を保存' }).click();
	await expect(row).toContainText('09:00');

	const viewer = await browser.newPage();
	try {
		await login(viewer, VIEWER_USERNAME, VIEWER_PASSWORD);
		await viewer.goto('/settings/reports');
		const readOnly = viewer.getByRole('region', { name: '帳票の 1 日の始まり' });
		await expect(readOnly.getByRole('row').filter({ hasText: applyFrom })).toContainText('09:00');
		await expect(readOnly.getByRole('button')).toHaveCount(0);
		await expect(readOnly.getByRole('columnheader', { name: '変えた人' })).toHaveCount(0);
	} finally {
		await viewer.close();
	}

	await section.getByRole('button', { name: `${applyFrom} を取り消し` }).click();
	await page.getByRole('alertdialog').getByRole('button', { name: '取り消す' }).click();
	await expect(section.getByText('設定はありません。どの日も 00:00 です。')).toBeVisible();
});
