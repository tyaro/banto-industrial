import { expect, test, type Route } from '@playwright/test';
import { ensureLoggedIn } from './banto-hub-auth';

test('DB 登録受付を停止し、調査を閉じてから確認付きで再開する', async ({ page }) => {
	await page.goto('/login');
	await ensureLoggedIn(page);
	// 共有 Hub の受付状態を変えないよう、この試験の管理 API のみ差し替える。
	let enabled = true;
	let investigating = false;
	const at = '2026-12-19 00:00:00';
	const report = { sourceId: 'line_A', correlationId: 'run-1', requestId: 42 };
	const mutations: string[] = [];
	await page.route('**/api/db-command-*', (route) => respond(route));
	await page.route('**/api/db-command-investigations/*/close', (route) => respond(route));
	async function respond(route: Route) {
		const req = route.request();
		const pathname = new URL(req.url()).pathname;
		if (req.method() === 'PUT') {
			const body = req.postDataJSON();
			enabled = body.enabled;
			expect(body).toEqual(
				enabled
					? { enabled: true, transactionsEnded: true, replayPrevented: true, autoResume: false }
					: { enabled: false }
			);
			mutations.push(enabled ? 'resume' : 'stop');
		} else if (req.method() === 'POST') {
			if (pathname.endsWith('/7/close')) {
				expect(req.postDataJSON()).toEqual({
					transactionsEnded: true,
					resolution: 'unprovable',
					comparison: 'match',
					evidence: 'database'
				});
				investigating = false;
				mutations.push('close');
			} else {
				expect(req.postDataJSON()).toEqual(report);
				investigating = true;
				enabled = false;
				mutations.push('open');
			}
		}
		await route.fulfill({
			json: {
				enabled,
				autoResume: false,
				stopUnsaved: false,
				resumesAfterRecovery: false,
				unknownReplies: [],
				inFlight: 0,
				pending: 0,
				unresolved: investigating ? 1 : 0,
				auditFailed: false,
				lastAuditFailureAt: at,
				slots: [
					{ kind: 'dataset', capacity: 8, inUse: 3, waiting: 2, timeouts: 4 },
					{ kind: 'command', capacity: 4, inUse: 0, waiting: 0, timeouts: 1 }
				],
				investigations: investigating
					? [{ ...report, id: 7, openedAt: at, result: 'unknown' }]
					: [],
				recent: [
					{
						id: 42,
						at,
						correlationId: 'run-1',
						result: 'unknown',
						reason: 'timeout',
						resourceId: 3,
						contractVersion: 'batch-v1'
					}
				],
				retention: [{ category: 'command', count: 1, oldestAt: at }]
			}
		});
	}
	await page.goto('/db-resources');
	const button = (name: string) => page.getByRole('button', { name, exact: true });
	const accept = () => page.once('dialog', (dialog) => dialog.accept());
	await expect(page.getByText(/PLC 書き込み受付 ・/)).toBeVisible();
	await button('DB 登録受付を停止').click();
	await expect(page.getByText('DB 登録受付 ・ 停止中')).toBeVisible();
	await expect(page.locator('time[datetime="2026-12-19T00:00:00Z"]')).toBeVisible();
	await page.getByText('用途別の実行枠と時間切れ').click();
	await expect(page.getByRole('row', { name: '照会 3 / 8 2 件 4 件' })).toBeVisible();
	await expect(page.getByRole('row', { name: '登録 0 / 4 0 件 1 件' })).toBeVisible();
	await page.getByText('直近の登録結果と監査の保持状況').click();
	await expect(page.getByRole('row').filter({ hasText: 'batch-v1' })).toContainText(
		'結果不明 ・ timeout'
	);
	await page.getByText('送信元での応答喪失を報告').click();
	await page.getByLabel('相関 ID', { exact: true }).fill('run-1');
	await page.getByLabel('要求 ID（任意）').fill('42');
	await expect(button('調査を登録')).toBeDisabled();
	await page.getByLabel('送信元 ID').fill('line_A');
	accept();
	await button('調査を登録').click();
	await expect(page.getByText('調査中 1 件')).toBeVisible();
	const resume = page.getByText('DB 登録受付の再開条件を確認');
	await expect(resume).toHaveCount(0);
	await button('照合結果を入力').click();
	await page.getByLabel('照合区分').selectOption('match');
	await page.getByRole('combobox', { name: '根拠' }).selectOption('database');
	await page.getByLabel('保存判定').selectOption('stored');
	await page.getByLabel('この案件の外部 DB 取引が終了したことを確認した').check();
	await expect(button('調査を終了')).toBeDisabled();
	await page.getByLabel('保存判定').selectOption('unprovable');
	accept();
	await button('調査を終了').click();
	await resume.click();
	await expect(button('DB 登録受付を再開')).toBeDisabled();
	await page.getByLabel(/切断した接続を含め/).check();
	await expect(button('DB 登録受付を再開')).toBeDisabled();
	await page.getByLabel(/元の要求が再実行されない/).check();
	accept();
	await button('DB 登録受付を再開').click();
	await expect(page.getByText('DB 登録受付 ・ 受付中')).toBeVisible();
	expect(mutations).toEqual(['stop', 'open', 'close', 'resume']);
});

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
