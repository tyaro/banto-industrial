/**
 * グループの設定の「ほかのアプリからの書込みを許可（読み書き可）」
 * （docs/simple-tag-setup-design.md §4.2、口は docs/hub/hub-access-simplification-design.md §5.7）。
 * 前提データは REST で作る（`simulation: true`、実 PLC 不要）。
 */
import { expect, test, type Page } from '@playwright/test';
import { CSRF_HEADERS, fetchAuthToken, injectAuthToken } from './banto-hub-auth';
import { cleanupFixtures } from './banto-hub-fixture-cleanup';

const CONN = 'e2e-write-perm-conn';
const GROUP = 'e2e-write-perm-group';
const OTHER_GROUP = 'e2e-write-perm-other-group';
const TAG = 'e2e-write-perm-tag';
const HEARTBEAT = 'e2e-write-perm-heartbeat';
const ADDED = 'e2e-write-perm-added';
const VIEWER_PREFIX = 'e2e-wp-viewer-';
const NAME = 'ほかのアプリからの書込みを許可（読み書き可）';
const NOT_APPLIED = 'もう一度許可を設定してください（E2E）';

test.describe.serial('banto-hub タグ登録: グループの書込みの許可', () => {
	let page: Page;
	let headers: Record<string, string>;
	let groupId: number;
	let connId: number;
	let path: string;
	let puts = 0;

	const panel = () => page.getByRole('region', { name: NAME });
	const toggle = () => panel().getByRole('switch', { name: NAME });
	const dialog = () => page.getByRole('alertdialog');
	const writableCell = () =>
		page
			.getByRole('row')
			.filter({ has: page.getByRole('gridcell', { name: TAG, exact: true }) })
			.getByRole('gridcell')
			.last();

	async function createTag(name: string, address: string, extra: object = {}): Promise<number> {
		const res = await page.request.post('/api/tags', {
			headers,
			data: {
				name,
				collectionGroupId: groupId,
				address,
				dataType: 'u16',
				decimals: 0,
				enabled: true,
				tagKind: 'plc',
				...extra
			}
		});
		expect(res.ok(), await res.text()).toBe(true);
		return ((await res.json()) as { id: number }).id;
	}

	/** 次の PUT だけを 500 にする。`forward` なら先に実サーバーへ通す（保存はされる）。 */
	async function failNextPut(forward: boolean): Promise<void> {
		await page.route(
			(url) => url.pathname === path,
			async (route) => {
				if (route.request().method() !== 'PUT') return route.fallback();
				if (forward) expect((await route.fetch()).ok()).toBe(true);
				await route.fulfill({
					status: 500,
					json: { error: 'write_permission_not_applied', message: NOT_APPLIED }
				});
				await page.unrouteAll({ behavior: 'default' });
			}
		);
	}

	const retryButton = () => panel().getByRole('button', { name: 'もう一度設定する' });

	async function tagWritable(): Promise<boolean | undefined> {
		const res = await page.request.get('/api/tags', { headers });
		const tags = (await res.json()) as Array<{ name: string; writable: boolean }>;
		return tags.find((t) => t.name === TAG)?.writable;
	}

	async function deleteViewers(): Promise<void> {
		const res = await page.request.get('/api/users', { headers });
		const users = (await res.json()) as Array<{ id: number; username: string }>;
		for (const user of users.filter((u) => u.username.startsWith(VIEWER_PREFIX))) {
			await page.request.delete(`/api/users/${user.id}`, { headers });
		}
	}

	async function openSettings(): Promise<void> {
		await page.goto(`/tags?target=group:${groupId}&tab=settings`);
		await expect(toggle()).toBeVisible();
	}

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage();
		await page.goto('/login');
		const token = await fetchAuthToken(page.request);
		await injectAuthToken(page, token);
		headers = { ...CSRF_HEADERS, Authorization: `Bearer ${token}` };
		await deleteViewers();
		await cleanupFixtures(page.request, headers, {
			groupNames: [GROUP, OTHER_GROUP],
			connectionNames: [CONN]
		});

		const connRes = await page.request.post('/api/plc-connections', {
			headers,
			data: {
				name: CONN,
				protocol: 'modbus-tcp',
				enabled: true,
				simulation: true,
				settings: { host: '127.0.0.1', port: 502, unit_id: 1 }
			}
		});
		expect(connRes.ok()).toBe(true);
		connId = ((await connRes.json()) as { id: number }).id;
		const groupRes = await page.request.post('/api/collection-groups', {
			headers,
			data: { name: GROUP, plcConnectionId: connId, periodMs: 1000, enabled: true }
		});
		expect(groupRes.ok()).toBe(true);
		groupId = ((await groupRes.json()) as { id: number }).id;
		path = `/api/collection-groups/${groupId}/write-permission`;
		await createTag(TAG, '40001');
		page.on('request', (request) => {
			if (request.method() === 'PUT' && new URL(request.url()).pathname === path) puts++;
		});
	});

	test.afterAll(async () => {
		await deleteViewers();
		await cleanupFixtures(page.request, headers, {
			groupNames: [GROUP, OTHER_GROUP],
			connectionNames: [CONN]
		});
		await page.close();
	});

	test('1. 確認を取り消すと、何も送らない', async () => {
		await openSettings();
		await expect(toggle()).toBeChecked();
		await toggle().click();
		await expect(dialog()).toContainText('書けなくなるタグ 1 件');
		await expect(dialog()).toContainText(TAG);
		await dialog().getByRole('button', { name: 'キャンセル' }).click();
		await expect(dialog()).toBeHidden();
		await expect(toggle()).toBeChecked();
		expect(puts).toBe(0);
	});

	test('2. 読み取り専用にするとタグの可否が変わり、許可へ戻すと戻る。未保存の入力は残る', async () => {
		await openSettings();
		const settings = page.getByTestId('tag-settings-pane');
		await settings.getByLabel('収集周期').selectOption('500');
		await settings.getByLabel('名前').fill('e2e-write-perm-unsaved');

		await toggle().click();
		await dialog().getByRole('button', { name: '読み取り専用にする' }).click();
		await expect(toggle()).not.toBeChecked();
		await expect(panel()).toContainText('読み取り専用');
		expect(await tagWritable()).toBe(false);
		await expect(settings.getByLabel('収集周期')).toHaveValue('500');
		await expect(settings.getByLabel('名前')).toHaveValue('e2e-write-perm-unsaved');

		// 未保存の入力は捨てて一覧へ移る。
		page.once('dialog', (d) => void d.accept());
		await page.getByRole('tab', { name: 'タグ一覧' }).click();
		await expect(writableCell()).toHaveText('いいえ');

		await page.getByRole('tab', { name: '設定' }).click();
		await toggle().click();
		await expect(dialog()).toContainText('書けるようになるタグ 1 件');
		await expect(dialog()).toContainText('書込みに使える公開中の経路: REST・gRPC・MCP');
		await dialog().getByRole('button', { name: '許可する' }).click();
		await expect(toggle()).toBeChecked();
		expect(await tagWritable()).toBe(true);
		await page.getByRole('tab', { name: 'タグ一覧' }).click();
		await expect(writableCell()).toHaveText('はい');
	});

	test('3. タグの編集を開いたまま許可が変わっても、読み直すと保存前の確認が新しい可否になる', async () => {
		await page.goto(`/tags?target=group:${groupId}`);
		await page.getByRole('gridcell', { name: TAG, exact: true }).click();
		const pane = page.getByRole('complementary', { name: `${TAG} を編集` });
		const confirmRow = pane.locator('.confirm-row').filter({ hasText: '書き込み許可' });
		await expect(confirmRow.locator('dd')).toHaveText('許可');

		const shown = (await (await page.request.get(path, { headers })).json()) as {
			confirmation: string;
		};
		const put = async (writable: boolean, confirmation: string) => {
			const res = await page.request.put(path, {
				headers: { ...headers, 'X-Banto-Expected-Write-Permission': confirmation },
				data: { writable }
			});
			expect(res.ok(), await res.text()).toBe(true);
			return ((await res.json()) as { confirmation: string }).confirmation;
		};
		const next = await put(false, shown.confirmation);
		await page.getByTestId('tag-config-changed-reload').click();
		await expect(confirmRow.locator('dd')).toHaveText('不許可');
		await put(true, next);
	});

	test('4. 確認を出した後にタグが増えると、409 で保存せず理由を出す', async () => {
		await openSettings();
		await toggle().click();
		await expect(dialog()).toContainText('書けなくなるタグ 1 件');
		await createTag(ADDED, '40002');
		await dialog().getByRole('button', { name: '読み取り専用にする' }).click();
		await expect(panel().getByRole('alert')).toContainText('変わりました');
		await expect(toggle()).toBeChecked();
		expect(await tagWritable()).toBe(true);
		// やり直すと、最新の内容の確認が出る。
		await toggle().click();
		await expect(dialog()).toContainText('書けなくなるタグ 2 件');
		await dialog().getByRole('button', { name: 'キャンセル' }).click();
	});

	test('5. 自分の切り替えでは「設定が変わった」を出さず、ほかの所の変更では出す', async () => {
		await openSettings();
		const notice = page.getByTestId('tag-config-changed');
		const other = await page.request.post('/api/collection-groups', {
			headers,
			data: { name: OTHER_GROUP, plcConnectionId: connId, periodMs: 1000, enabled: true }
		});
		expect(other.ok(), await other.text()).toBe(true);
		await expect(notice).toBeVisible();

		// 切り替えの後の読み直しで一覧は最新になるので、出ていた知らせも消える。
		await toggle().click();
		await dialog().getByRole('button', { name: '読み取り専用にする' }).click();
		await expect(toggle()).not.toBeChecked();
		await expect(notice).toBeHidden();
		// 知らせは WS の受信から 500ms の debounce の後に出る。出ないことを示す合図は
		// 画面に無いので、ここだけ時間で待つ。
		await page.waitForTimeout(1500);
		await expect(notice).toBeHidden();

		await toggle().click();
		await dialog().getByRole('button', { name: '許可する' }).click();
		await expect(toggle()).toBeChecked();
	});

	test('6. 保存された後の反映の失敗は、確認なしで同じ値を設定し直せる', async () => {
		await openSettings();
		await failNextPut(true);
		await toggle().click();
		await dialog().getByRole('button', { name: '読み取り専用にする' }).click();
		await expect(panel().getByRole('alert')).toContainText(NOT_APPLIED);
		await expect(toggle()).not.toBeChecked();

		const before = puts;
		await retryButton().click();
		await expect(retryButton()).toBeHidden();
		await expect(dialog()).toBeHidden();
		expect(puts).toBe(before + 1);
		await expect(panel().getByRole('alert')).toBeHidden();
		await expect(toggle()).not.toBeChecked();
	});

	test('7. 保存されなかった失敗は確認を出して設定し直し、生存信号があっても同じ値は送れる', async () => {
		await openSettings();
		await failNextPut(false);
		await toggle().click();
		await dialog().getByRole('button', { name: '許可する' }).click();
		await expect(panel().getByRole('alert')).toContainText(NOT_APPLIED);
		await expect(toggle()).not.toBeChecked();

		await retryButton().click();
		await expect(dialog()).toContainText('書けるようになるタグ');
		await dialog().getByRole('button', { name: '許可する' }).click();
		await expect(toggle()).toBeChecked();
		await expect(retryButton()).toBeHidden();

		await toggle().click();
		await dialog().getByRole('button', { name: '読み取り専用にする' }).click();
		await expect(toggle()).not.toBeChecked();
		await failNextPut(true);
		await toggle().click();
		await dialog().getByRole('button', { name: '許可する' }).click();
		await expect(retryButton()).toBeVisible();
		const heartbeat = await createTag(HEARTBEAT, '40003', { writeKind: 'heartbeat' });
		await retryButton().click();
		await expect(retryButton()).toBeHidden();
		await expect(toggle()).toBeChecked();
		const del = await page.request.delete(`/api/tags/${heartbeat}`, { headers });
		expect(del.ok(), await del.text()).toBe(true);
	});

	test('8. 生存信号のタグがあると、スイッチは無効で理由を出す', async () => {
		await createTag(HEARTBEAT, '40003', { writeKind: 'heartbeat' });
		await openSettings();
		await expect(toggle()).toBeDisabled();
		await expect(panel()).toContainText(`生存信号のタグ（${HEARTBEAT}）`);
	});

	test('9. 閲覧者には状態だけを見せ、切り替えられない', async ({ browser }) => {
		const username = `${VIEWER_PREFIX}${Date.now()}`;
		const password = 'E2eWritePerm1';
		const createRes = await page.request.post('/api/users', {
			headers,
			data: { username, password, displayName: 'E2E 閲覧者', role: 'viewer' }
		});
		expect(createRes.ok(), await createRes.text()).toBe(true);
		const context = await browser.newContext();
		try {
			const viewer = await context.newPage();
			await viewer.goto('/login');
			const loginRes = await viewer.request.post('/api/auth/login', {
				headers: CSRF_HEADERS,
				data: { username, password }
			});
			const { token } = (await loginRes.json()) as { token: string };
			await injectAuthToken(viewer, token);
			await viewer.goto(`/tags?target=group:${groupId}&tab=settings`);
			const region = viewer.getByRole('region', { name: NAME });
			await expect(region.getByRole('switch')).toBeChecked();
			await expect(region.getByRole('switch')).toBeDisabled();
		} finally {
			await context.close();
		}
	});
});
