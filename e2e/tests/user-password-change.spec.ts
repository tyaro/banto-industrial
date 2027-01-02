/**
 * パスワードの変更が必要な人（`must_change_password`）は、`/password-change` で変えるまで
 * ほかの画面に入れない。
 *
 * ファイル名: 管理者アカウントは `smoke.spec.ts` と同じものを使うので、辞書順でそれより後。
 */
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { E2E_ADMIN } from '../first-admin';

const OLD_PASSWORD = 'E2eTempPass1';
const NEW_PASSWORD = 'E2eChangedPass2';

const CSRF_HEADERS = { 'X-Banto-Client': 'banto' } as const;
const TOKEN_STORAGE_KEY = 'banto.auth.token';

async function tokenOf(request: APIRequestContext, username: string, password: string) {
	const response = await request.post('/api/auth/login', {
		headers: CSRF_HEADERS,
		data: { username, password }
	});
	const body = (await response.json()) as { success: boolean; token?: string };
	expect(body.success).toBe(true);
	return body.token!;
}

async function login(page: Page, username: string, password: string) {
	await page.getByLabel('ユーザー名').fill(username);
	await page.getByLabel('パスワード').fill(password);
	await page.getByRole('button', { name: 'ログイン', exact: true }).click();
}

const current = (page: Page) => page.getByLabel('今のパスワード');
const next = (page: Page) => page.getByLabel('新しいパスワード（8文字以上）');
const confirmation = (page: Page) => page.getByLabel('新しいパスワード（確認）');
const change = (page: Page) => page.getByRole('button', { name: 'パスワードを変更' });

async function fill(page: Page, password: string, repeated: string) {
	await current(page).fill(OLD_PASSWORD);
	await next(page).fill(password);
	await confirmation(page).fill(repeated);
}

test('パスワードの変更が必要な人は、変えるまで変更の画面だけになる', async ({ page, request }) => {
	const adminToken = await tokenOf(request, E2E_ADMIN.username, E2E_ADMIN.password);
	const headers = { ...CSRF_HEADERS, Authorization: `Bearer ${adminToken}` };
	const stamp = Date.now();
	const names = [`e2e-pwchange-a-${stamp}`, `e2e-pwchange-b-${stamp}`];
	const ids: number[] = [];
	const onChangeScreen = async (username: string) => {
		await expect(page).toHaveURL(/\/password-change$/);
		await expect(page.getByRole('heading', { name: 'パスワードの変更' })).toBeVisible();
		await expect(page.locator('form strong')).toHaveText(username);
	};

	try {
		for (const username of names) {
			const created = await request.post('/api/users', {
				headers,
				data: { username, password: OLD_PASSWORD, displayName: 'E2E 変更が必要', role: 'viewer' }
			});
			expect(created.ok(), await created.text()).toBe(true);
			const { id } = (await created.json()) as { id: number };
			ids.push(id);
			const marked = await request.put(`/api/users/${id}/must-change-password`, {
				headers,
				data: { mustChangePassword: true }
			});
			expect(marked.ok(), await marked.text()).toBe(true);
		}
		const [first, second] = names;

		await page.goto('/login');
		await login(page, first, OLD_PASSWORD);
		await onChangeScreen(first);
		await expect(page).toHaveTitle('パスワードの変更 - ChronoGazer');

		for (const path of ['/monitor', '/settings/account']) {
			await page.goto(path);
			await onChangeScreen(first);
		}

		await fill(page, NEW_PASSWORD, `${NEW_PASSWORD}x`);
		await change(page).click();
		await expect(page.getByRole('alert').filter({ hasText: '一致しません' })).toBeVisible();

		// このタブの資格情報が別の人のものに替わったら、何も送らずに入力を消す。
		const otherToken = await tokenOf(request, second, OLD_PASSWORD);
		await fill(page, NEW_PASSWORD, NEW_PASSWORD);
		const sent: string[] = [];
		page.on('request', (r) => {
			if (r.url().endsWith('/api/auth/change-password')) sent.push(r.url());
		});
		await page.evaluate(
			([key, value]) => sessionStorage.setItem(key, value),
			[TOKEN_STORAGE_KEY, otherToken]
		);
		await change(page).click();
		await onChangeScreen(second);
		for (const field of [current(page), next(page), confirmation(page)]) {
			await expect(field).toHaveValue('');
		}
		expect(sent).toEqual([]);

		await page.getByRole('button', { name: 'ログアウト' }).click();
		await expect(page).toHaveURL(/\/login$/);

		await login(page, first, OLD_PASSWORD);
		await onChangeScreen(first);
		await fill(page, NEW_PASSWORD, NEW_PASSWORD);
		await change(page).click();
		await expect(page).toHaveURL(/\/monitor$/);

		await page.getByRole('button', { name: 'ログアウト' }).click();
		await expect(page).toHaveURL(/\/login$/);
		await login(page, first, NEW_PASSWORD);
		await expect(page).toHaveURL(/\/monitor$/);
	} finally {
		for (const id of ids) {
			const deleted = await request.delete(`/api/users/${id}`, { headers });
			expect(deleted.ok(), await deleted.text()).toBe(true);
		}
	}
});
