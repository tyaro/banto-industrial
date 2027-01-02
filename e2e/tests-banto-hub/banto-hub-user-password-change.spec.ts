/**
 * パスワードの変更が必要な人（`must_change_password`）は、`/password-change` で変えるまで
 * ほかの画面に入れない。
 */
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { CSRF_HEADERS, fetchAuthToken, TOKEN_STORAGE_KEY } from './banto-hub-auth';

const OLD_PASSWORD = 'E2eTempPass1';
const NEW_PASSWORD = 'E2eChangedPass2';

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

// トーストは自分で消えるので、出ていないことは待ち直さずに数える。
const successToast = (page: Page) => page.getByText('パスワードを変更しました');

/** 管理者として `names` の利用者を作り（`marked` の人に印を付ける）、`run` の後で消す。 */
async function withUsers(
	request: APIRequestContext,
	names: string[],
	marked: string[],
	run: () => Promise<void>
) {
	const adminToken = await fetchAuthToken(request);
	const headers = { ...CSRF_HEADERS, Authorization: `Bearer ${adminToken}` };
	const ids: number[] = [];
	try {
		for (const username of names) {
			const created = await request.post('/api/users', {
				headers,
				data: { username, password: OLD_PASSWORD, displayName: 'E2E 変更が必要', role: 'viewer' }
			});
			expect(created.ok(), await created.text()).toBe(true);
			const { id } = (await created.json()) as { id: number };
			ids.push(id);
			if (!marked.includes(username)) continue;
			const put = await request.put(`/api/users/${id}/must-change-password`, {
				headers,
				data: { mustChangePassword: true }
			});
			expect(put.ok(), await put.text()).toBe(true);
		}
		await run();
	} finally {
		for (const id of ids) {
			const deleted = await request.delete(`/api/users/${id}`, { headers });
			expect(deleted.ok(), await deleted.text()).toBe(true);
		}
	}
}

/** `username` でログインして、変更を送れるところまで入力する。 */
async function readyToChange(page: Page, username: string) {
	await page.goto('/login');
	await login(page, username, OLD_PASSWORD);
	await expect(page).toHaveURL(/\/password-change$/);
	await fill(page, NEW_PASSWORD, NEW_PASSWORD);
}

test('パスワードの変更が必要な人は、変えるまで変更の画面だけになる', async ({ page, request }) => {
	const stamp = Date.now();
	const names = [`e2e-pwchange-a-${stamp}`, `e2e-pwchange-b-${stamp}`];
	const onChangeScreen = async (username: string) => {
		await expect(page).toHaveURL(/\/password-change$/);
		await expect(page.getByRole('heading', { name: 'パスワードの変更' })).toBeVisible();
		await expect(page.locator('form strong')).toHaveText(username);
	};

	await withUsers(request, names, names, async () => {
		const [first, second] = names;

		await page.goto('/login');
		await login(page, first, OLD_PASSWORD);
		await onChangeScreen(first);
		await expect(page).toHaveTitle('パスワードの変更 - banto-hub');

		for (const path of ['/status', '/settings/account']) {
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
		await expect(page).toHaveURL(/\/status$/);

		await page.getByRole('button', { name: 'ログアウト' }).click();
		await expect(page).toHaveURL(/\/login$/);
		await login(page, first, NEW_PASSWORD);
		await expect(page).toHaveURL(/\/status$/);
	});
});

test('見張りの別窓は、本体で変更すると開き直さずに見張りへ戻る', async ({ page, request }) => {
	const username = `e2e-pwchange-panel-${Date.now()}`;
	const ticket = 'fedcba9876543210fedcba9876543210';

	await withUsers(request, [username], [username], async () => {
		await page.goto('/login');
		await login(page, username, OLD_PASSWORD);
		await expect(page).toHaveURL(/\/password-change$/);
		const token = await page.evaluate((key) => sessionStorage.getItem(key), TOKEN_STORAGE_KEY);

		// ブラウザには pop-out が無いので、開いた窓の役（本体のトークンを切符の持ち主へ渡す）は
		// 遷移しない別のページが務める（banto-hub-tags-watch-popout.spec.ts と同じ受け渡し）。
		const opener = await page.context().newPage();
		await opener.goto('/panel/log');
		await opener.evaluate(
			({ ticket, token }) => {
				const channel = new BroadcastChannel('banto.auth.panel-session');
				channel.onmessage = (event) => {
					const m = event.data as Record<string, unknown> | null;
					if (m?.banto === 'panel-session' && m.type === 'request' && m.ticket === ticket) {
						channel.postMessage({ banto: 'panel-session', v: 1, type: 'session', ticket, token });
					}
				};
			},
			{ ticket, token }
		);
		const panel = await page.context().newPage();
		await panel.goto(`/panel/watch#panel-session=${ticket}`);
		await expect(panel.getByTestId('panel-status-password-change')).toBeVisible();
		await expect(panel.getByTestId('watch-window')).toHaveCount(0);

		await fill(page, NEW_PASSWORD, NEW_PASSWORD);
		await change(page).click();
		await expect(page).toHaveURL(/\/status$/);

		await expect(panel.getByTestId('watch-window')).toBeVisible({ timeout: 10_000 });
		await expect(panel.getByTestId('panel-status-password-change')).toHaveCount(0);
	});
});

for (const otherMarked of [true, false]) {
	test(`変更の応答を待つ間に別の人（印${otherMarked ? 'あり' : 'なし'}）へ替わったら、結果を出さない`, async ({
		page,
		request
	}) => {
		const stamp = Date.now();
		const first = `e2e-late-a-${stamp}`;
		const second = `e2e-late-b-${stamp}`;
		await withUsers(request, [first, second], otherMarked ? [first, second] : [first], async () => {
			const otherToken = await tokenOf(request, second, OLD_PASSWORD);
			await readyToChange(page, first);

			const arrived = Promise.withResolvers<void>();
			const release = Promise.withResolvers<void>();
			await page.route('**/api/auth/change-password', async (route) => {
				const response = await route.fetch();
				arrived.resolve();
				await release.promise;
				await route.fulfill({ response });
			});
			await change(page).click();
			await arrived.promise;
			await page.evaluate(
				([key, value]) => sessionStorage.setItem(key, value),
				[TOKEN_STORAGE_KEY, otherToken]
			);
			release.resolve();

			if (otherMarked) {
				await expect(page.locator('form strong')).toHaveText(second);
				for (const field of [current(page), next(page), confirmation(page)]) {
					await expect(field).toHaveValue('');
				}
			} else {
				await expect(page).toHaveURL(/\/status$/);
			}
			expect(await successToast(page).count()).toBe(0);
			await expect(page.locator('form').getByRole('alert')).toHaveCount(0);

			// 変わったのは A だけ。
			await tokenOf(request, first, NEW_PASSWORD);
			await tokenOf(request, second, OLD_PASSWORD);
		});
	});
}

test('変更が済んで応答だけ失ったら、送り直さず普段の画面へ移る', async ({ page, request }) => {
	const username = `e2e-lost-${Date.now()}`;
	await withUsers(request, [username], [username], async () => {
		await readyToChange(page, username);
		let sent = 0;
		await page.route('**/api/auth/change-password', async (route) => {
			sent += 1;
			await route.fetch();
			await route.abort();
		});
		await change(page).click();
		await expect(page).toHaveURL(/\/status$/);
		expect(sent).toBe(1);
		expect(await successToast(page).count()).toBe(0);
		await tokenOf(request, username, NEW_PASSWORD);
	});
});

test('変更がサーバーに届かなければ、エラーを出して変更の画面に残る', async ({ page, request }) => {
	const username = `e2e-unsent-${Date.now()}`;
	await withUsers(request, [username], [username], async () => {
		await readyToChange(page, username);
		await page.route('**/api/auth/change-password', (route) => route.abort());
		await change(page).click();
		await expect(page.locator('form').getByRole('alert')).toBeVisible();
		await expect(page).toHaveURL(/\/password-change$/);
		await tokenOf(request, username, OLD_PASSWORD);
		await page.reload();
		await expect(page).toHaveURL(/\/password-change$/);
	});
});
