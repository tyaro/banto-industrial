/**
 * #1281 PR2: 見張りの窓を OS の別ウィンドウへ出す画面の受け入れテスト（ブラウザ版）。
 *
 * Tauri のシェルは動かさない（実機の確認は別）。ブラウザで確かめられるのは次の 4 つ:
 * 1. `/tags` では別ウィンドウへ出す ⧉ のボタンが出ない（`onPopOut` は Tauri のときだけ渡す）。
 * 2. `/panel/watch` を未ログインで開くと、ログイン画面へ遷移せず「メインの窓でログイン」の案内だけが出る。
 * 3. `/panel/log` のような知らない id は「この窓は使えません」だけ（ログイン済みでも）。
 * 4. ログイン済みで `/panel/watch` を開くと、保存した見張りの一覧が外部名で描かれ、`<title>` は「見張り」。
 *
 * 最初と最後に保存した見張りの一覧を消す（後の spec のため）。
 */
import { expect, test, type Page } from '@playwright/test';
import { CSRF_HEADERS, fetchAuthToken, injectAuthToken } from './banto-hub-auth';

const RUN_ID = Date.now();
const CONNECTION_NAME = `e2e-popout-plc-${RUN_ID}`;
const GROUP_NAME = `e2e-popout-group-${RUN_ID}`;
const TAG_A = `e2e-popout-a-${RUN_ID}`;
const NAME_A = `${CONNECTION_NAME}.${GROUP_NAME}.${TAG_A}`;
const WATCH_SETTING = '/api/ui-settings/hub.watch.v1';
const WIDE = { width: 1920, height: 1080 };

test.describe.serial('banto-hub 見張りの別ウィンドウ (#1281 PR2)', () => {
	let page: Page;
	let authedHeaders: Record<string, string>;
	let connectionId: number;
	let groupId: number;
	let tagId: number;

	async function clearWatch(): Promise<void> {
		const res = await page.request.put(WATCH_SETTING, {
			headers: authedHeaders,
			data: { value: '' }
		});
		expect(res.ok(), await res.text()).toBe(true);
	}

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage({ viewport: WIDE });
		await page.goto('/login');
		const token = await fetchAuthToken(page.request);
		await injectAuthToken(page, token);
		authedHeaders = { ...CSRF_HEADERS, Authorization: `Bearer ${token}` };
		await clearWatch();

		const connectionRes = await page.request.post('/api/plc-connections', {
			headers: authedHeaders,
			data: {
				name: CONNECTION_NAME,
				protocol: 'modbus-tcp',
				enabled: true,
				simulation: true,
				settings: { host: '127.0.0.1', port: 502, unit_id: 1 }
			}
		});
		expect(connectionRes.ok()).toBe(true);
		connectionId = ((await connectionRes.json()) as { id: number }).id;
		const groupRes = await page.request.post('/api/collection-groups', {
			headers: authedHeaders,
			data: { name: GROUP_NAME, plcConnectionId: connectionId, periodMs: 1000, enabled: true }
		});
		expect(groupRes.ok()).toBe(true);
		groupId = ((await groupRes.json()) as { id: number }).id;
		const tagRes = await page.request.post('/api/tags', {
			headers: authedHeaders,
			data: {
				name: TAG_A,
				collectionGroupId: groupId,
				address: '40001',
				dataType: 'i16',
				unit: null,
				decimals: 0,
				enabled: true,
				writable: false,
				tagKind: 'plc'
			}
		});
		expect(tagRes.ok()).toBe(true);
		tagId = ((await tagRes.json()) as { id: number }).id;
		const saved = await page.request.put(WATCH_SETTING, {
			headers: authedHeaders,
			data: { value: JSON.stringify({ schema: 1, tags: [tagId], applied: [] }) }
		});
		expect(saved.ok(), await saved.text()).toBe(true);
	});

	test.afterAll(async () => {
		await clearWatch();
		await page.request.delete(`/api/tags/${tagId}`, { headers: authedHeaders });
		await page.request.delete(`/api/collection-groups/${groupId}`, { headers: authedHeaders });
		await page.request.delete(`/api/plc-connections/${connectionId}`, { headers: authedHeaders });
		await page.close();
	});

	test('1. ブラウザの /tags には別ウィンドウへ出すボタンが出ない', async () => {
		await page.goto('/tags');
		await expect(page.getByRole('heading', { level: 2, name: 'タグ登録' })).toBeVisible();
		await page.getByTestId('tag-view-menu').click();
		const item = page.getByRole('menuitemcheckbox', { name: '見張り' });
		if ((await item.getAttribute('aria-checked')) !== 'true') await item.click();
		else await page.keyboard.press('Escape');
		await expect(page.getByTestId('watch-panel')).toBeVisible();
		await expect(page.locator('.popout-btn')).toHaveCount(0);
	});

	test('2. 未ログインの /panel/watch はログインの案内だけを出し、遷移しない', async ({
		browser
	}) => {
		const anon = await browser.newPage({ viewport: WIDE });
		try {
			await anon.goto('/panel/watch');
			await expect(anon.getByTestId('panel-status-login-required')).toContainText(
				'メインの窓でログイン'
			);
			expect(new URL(anon.url()).pathname).toBe('/panel/watch');
			await expect(anon.getByTestId('watch-window')).toHaveCount(0);
		} finally {
			await anon.close();
		}
	});

	test('3. 知らない id は使えません（ログイン済みでも）', async () => {
		await page.goto('/panel/log');
		await expect(page.getByTestId('panel-status-unknown')).toContainText('この窓は使えません');
		await expect(page.getByTestId('watch-window')).toHaveCount(0);
	});

	test('4. ログイン済みの /panel/watch は見張りの一覧を描き、題名は「見張り」', async () => {
		await page.goto('/panel/watch');
		await expect(page).toHaveTitle('見張り');
		await expect(page.getByTestId('watch-window')).toBeVisible();
		const rows = page.getByTestId('watch-row');
		await expect(rows).toHaveCount(1);
		await expect(rows.first()).toContainText(NAME_A);
	});
});
