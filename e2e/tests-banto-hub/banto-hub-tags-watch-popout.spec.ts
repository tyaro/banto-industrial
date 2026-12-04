/**
 * #1281 PR2: 見張りの窓を OS の別ウィンドウへ出す画面の受け入れテスト（ブラウザ版）。
 *
 * Tauri のシェルは動かさない（実機の確認は別）。ブラウザで確かめられるのは次の 7 つ:
 * 1. `/tags` では別ウィンドウへ出す ⧉ のボタンが出ない（`onPopOut` は Tauri のときだけ渡す）。
 * 2. `/panel/watch` を未ログインで開くと、ログイン画面へ遷移せず「メインの窓でログイン」の案内だけが出る。
 * 3. `/panel/log` のような知らない id は「この窓は使えません」だけ（ログイン済みでも）。
 * 4. 切符（`#panel-session=<切符>`）を持つ `/panel/watch` は、開いた窓から受け取ったセッションで、保存した
 *    見張りの一覧を外部名で描き、`<title>` は「見張り」（tyaro/banto#1128）。ブラウザには pop-out が無いので、
 *    開いた窓（メインの窓の `sharePanelSession`）の役は試験が同じ context のページで `BroadcastChannel` に
 *    答えて務める（banto の受け渡しの形 `{ banto: 'panel-session', v: 1, ... }`）。
 * 5. 開いた窓がセッションを手放すと「ログインが必要」になって見張りの行を残さず、また渡すと戻る。
 * 6. 切符の無い `/panel/watch` は、同じブラウザがログイン済みでも「ログインが必要」（web storage を読まない）。
 *
 * 7. 見張りが空の間に変わったタグの名前は、再開時の読み直しが 1 回失敗しても、注記を出したまま次の周期で追いつく。
 *
 * 最初と最後に保存した見張りの一覧を消す（後の spec のため）。
 */
import { expect, test, type Page } from '@playwright/test';
import { CSRF_HEADERS, TOKEN_STORAGE_KEY, fetchAuthToken, injectAuthToken } from './banto-hub-auth';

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
		// 同じ context のページの間で `BroadcastChannel` が届くよう、context から作る（4〜6）。
		page = await (await browser.newContext({ viewport: WIDE })).newPage();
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
		await page.context().close();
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

	const TICKET = '0123456789abcdef0123456789abcdef';

	/** 開いた窓（メインの窓）の役: 切符 `TICKET` の `watch` の問いにだけ、今のトークンで答える。 */
	async function actAsOpener(token: string | null): Promise<void> {
		await page.evaluate(
			({ ticket, token }) => {
				const w = window as unknown as {
					__e2eOpener?: { channel: BroadcastChannel; token: string | null };
				};
				if (!w.__e2eOpener) {
					const channel = new BroadcastChannel('banto.auth.panel-session');
					const opener = { channel, token: null as string | null };
					channel.onmessage = (event) => {
						const m = event.data as Record<string, unknown> | null;
						if (
							m?.banto === 'panel-session' &&
							m.v === 1 &&
							m.type === 'request' &&
							m.panel === 'watch' &&
							m.ticket === ticket
						) {
							channel.postMessage({
								banto: 'panel-session',
								v: 1,
								type: 'session',
								ticket,
								token: opener.token
							});
						}
					};
					w.__e2eOpener = opener;
				}
				w.__e2eOpener.token = token;
				w.__e2eOpener.channel.postMessage({
					banto: 'panel-session',
					v: 1,
					type: 'session',
					ticket,
					token
				});
			},
			{ ticket: TICKET, token }
		);
	}

	test('4. 切符を持つ /panel/watch は受け取ったセッションで見張りの一覧を描き、題名は「見張り」', async () => {
		await page.goto('/tags');
		await actAsOpener(authedHeaders.Authorization.replace(/^Bearer /, ''));
		const panel = await page.context().newPage();
		try {
			await panel.goto(`/panel/watch#panel-session=${TICKET}`);
			await expect(panel).toHaveTitle('見張り');
			await expect(panel.getByTestId('watch-window')).toBeVisible();
			const rows = panel.getByTestId('watch-row');
			await expect(rows).toHaveCount(1);
			await expect(rows.first()).toContainText(NAME_A);

			// 5. 開いた窓が手放す → ログインが必要（行を残さない）→ また渡す → 戻る。
			await actAsOpener(null);
			await expect(panel.getByTestId('panel-status-login-required')).toBeVisible();
			await expect(panel.getByTestId('watch-row')).toHaveCount(0);
			await actAsOpener(authedHeaders.Authorization.replace(/^Bearer /, ''));
			await expect(panel.getByTestId('watch-row')).toHaveCount(1);
		} finally {
			await panel.close();
		}
	});

	test('6. 切符の無い /panel/watch は、web storage にトークンがあってもログインが必要', async () => {
		const panel = await page.context().newPage();
		try {
			// メインの窓の provider が読む置き場（sessionStorage・localStorage）にトークンを置いても読まない。
			await panel.addInitScript(
				([key, token]) => {
					window.sessionStorage.setItem(key, token);
					window.localStorage.setItem(key, token);
				},
				[TOKEN_STORAGE_KEY, authedHeaders.Authorization.replace(/^Bearer /, '')]
			);
			await panel.goto('/panel/watch');
			await expect(panel.getByTestId('panel-status-login-required')).toBeVisible();
			await expect(panel.getByTestId('watch-window')).toHaveCount(0);
		} finally {
			// 同じ context のメインの窓が読み込むと loopback の掃除で失効させるので、残さない。
			await panel.evaluate((key) => window.localStorage.removeItem(key), TOKEN_STORAGE_KEY);
			await panel.close();
		}
	});

	test('7. 空の間のタグの変更は、再開時の読み直しが失敗しても注記つきで次の周期に追いつく', async () => {
		const token = authedHeaders.Authorization.replace(/^Bearer /, '');
		await clearWatch();
		await page.goto('/tags');
		await actAsOpener(token);
		const panel = await page.context().newPage();
		try {
			await panel.goto(`/panel/watch#panel-session=${TICKET}`);
			await expect(panel.getByTestId('watch-window')).toBeVisible();
			await expect(panel.getByTestId('watch-row')).toHaveCount(0);

			// 空の間にタグの名前を変える（窓は購読が止まっていて config_changed を取り逃す）。
			const current = await page.request.get(`/api/tags/${tagId}`, { headers: authedHeaders });
			expect(current.ok()).toBe(true);
			const revision = ((await current.json()) as { revision: number }).revision;
			const renamed = `${TAG_A}-renamed`;
			const put = await page.request.put(`/api/tags/${tagId}`, {
				headers: authedHeaders,
				data: {
					name: renamed,
					collectionGroupId: groupId,
					address: '40001',
					dataType: 'i16',
					decimals: 0,
					unit: null,
					enabled: true,
					writable: false,
					tagKind: 'plc',
					expectedRevision: revision
				}
			});
			expect(put.ok(), await put.text()).toBe(true);

			// タグ一覧の GET を 1 回だけ失敗させてから、同じタグを見張りに足す。
			let failed = 0;
			await panel.route(
				(url) => url.pathname === '/api/tags',
				async (route) => {
					if (route.request().method() === 'GET' && failed === 0) {
						failed += 1;
						await route.fulfill({ status: 500, body: 'boom' });
					} else {
						await route.continue();
					}
				}
			);
			const saved = await page.request.put(WATCH_SETTING, {
				headers: authedHeaders,
				data: { value: JSON.stringify({ schema: 1, tags: [tagId], applied: [] }) }
			});
			expect(saved.ok(), await saved.text()).toBe(true);

			// 窓を閉じずに、古い名前のまま注記が出る → 次の周期の再試行で新しい名前に戻り、注記が消える。
			await expect(panel.getByTestId('watch-window-registry-stale')).toBeVisible({
				timeout: 20_000
			});
			await expect(panel.getByTestId('watch-row').first()).toContainText(renamed, {
				timeout: 20_000
			});
			await expect(panel.getByTestId('watch-window-registry-stale')).toHaveCount(0);
			expect(failed).toBe(1);
		} finally {
			await panel.close();
		}
	});
});
