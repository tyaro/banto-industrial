/**
 * 接続・収集グループの保存が、欄の無い 422（`configuration`）で断られたときに理由を画面に出す。
 * 演算タグが参照している接続・グループの改名は本物の Hub が断る。作成のウィザードは、実サーバー
 * ではこの 422 を作れないので `page.route` で返す。前提データは REST で作る（実 PLC 不要）。
 */
import { expect, test, type Page } from '@playwright/test';
import { CSRF_HEADERS, fetchAuthToken, injectAuthToken } from './banto-hub-auth';
import { cleanupFixtures } from './banto-hub-fixture-cleanup';

const CONN = 'e2e-save-refusal-conn';
const GROUP = 'e2e-save-refusal-group';
const CALC_GROUP = 'e2e-save-refusal-calc';
const TAG = 'e2e-save-refusal-tag';
const NEW_NAME = 'e2e-save-refusal-new';
const REASON = `参照先タグが存在しません: ${CONN}.${GROUP}.${TAG}`;
const FIXTURES = { groupNames: [GROUP, CALC_GROUP], connectionNames: [CONN] };

test.describe.serial('banto-hub タグ登録: 接続・グループの保存が断られた理由', () => {
	let page: Page;
	let headers: Record<string, string>;
	let connId: number;
	let groupId: number;

	async function create(path: string, data: object): Promise<number> {
		const res = await page.request.post(path, { headers, data });
		expect(res.ok(), await res.text()).toBe(true);
		return ((await res.json()) as { id: number }).id;
	}

	async function row(path: string, id: number): Promise<Record<string, unknown>> {
		const res = await page.request.get(path, { headers });
		return ((await res.json()) as Array<Record<string, unknown>>).find((r) => r.id === id)!;
	}

	const settings = () => page.getByTestId('tag-settings-pane');
	const refusal = () => settings().getByRole('alert').filter({ hasText: REASON });
	const save = () => settings().getByRole('button', { name: '保存', exact: true }).click();

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage();
		await page.goto('/login');
		const token = await fetchAuthToken(page.request);
		await injectAuthToken(page, token);
		headers = { ...CSRF_HEADERS, Authorization: `Bearer ${token}` };
		await cleanupFixtures(page.request, headers, FIXTURES);

		connId = await create('/api/plc-connections', {
			name: CONN,
			protocol: 'modbus-tcp',
			enabled: true,
			simulation: true,
			settings: { host: '127.0.0.1', port: 502, unit_id: 1 }
		});
		groupId = await create('/api/collection-groups', {
			name: GROUP,
			plcConnectionId: connId,
			periodMs: 1000,
			enabled: true
		});
		await create('/api/tags', {
			name: TAG,
			collectionGroupId: groupId,
			address: '40001',
			dataType: 'u16',
			decimals: 0,
			enabled: true,
			tagKind: 'plc'
		});
		const conns = await page.request.get('/api/plc-connections', { headers });
		const calc = ((await conns.json()) as Array<{ id: number; name: string }>).find(
			(c) => c.name === 'calc'
		)!;
		const calcGroupId = await create('/api/collection-groups', {
			name: CALC_GROUP,
			plcConnectionId: calc.id,
			periodMs: 1000,
			enabled: true
		});
		await create('/api/tags', {
			name: 'e2e-save-refusal-ref',
			collectionGroupId: calcGroupId,
			address: '',
			dataType: 'f32',
			decimals: 0,
			enabled: true,
			tagKind: 'computed',
			expression: `${CONN}.${GROUP}.${TAG} * 2`,
			retain: false
		});
	});

	test.afterAll(async () => {
		await cleanupFixtures(page.request, headers, FIXTURES);
		await page.close();
	});

	test('1. グループの改名が断られたら理由を出して入力を残し、次の保存で消える', async () => {
		await page.goto(`/tags?target=group:${groupId}&tab=settings`);
		const name = settings().locator('#group-name');
		await name.fill(NEW_NAME);
		await save();
		await expect(refusal()).toBeVisible();
		await expect(name).toHaveValue(NEW_NAME);
		expect((await row('/api/collection-groups', groupId)).name).toBe(GROUP);

		await name.fill(GROUP);
		await save();
		await expect(refusal()).toBeHidden();
	});

	test('2. 接続の改名が断られたら理由を出して入力を残し、次の保存で消える', async () => {
		await page.goto(`/tags?target=connection:${connId}&tab=settings`);
		const name = settings().locator('#connection-name');
		await name.fill(NEW_NAME);
		await save();
		await expect(refusal()).toBeVisible();
		await expect(name).toHaveValue(NEW_NAME);
		expect((await row('/api/plc-connections', connId)).name).toBe(CONN);

		await name.fill(CONN);
		await save();
		await expect(refusal()).toBeHidden();
	});

	test('3. 作成のウィザードでも、欄の無いエラーを「作成」の近くに出し、入力を残す', async () => {
		const wizards = [
			{ button: 'PLC接続を追加', path: '/api/plc-connections', input: '#connection-name' },
			{ button: '収集グループを追加', path: '/api/collection-groups', input: '#group-name' }
		];
		for (const { button, path, input } of wizards) {
			await page.goto('/tags');
			await page.route(
				(url) => url.pathname === path,
				(route) =>
					route.request().method() === 'POST'
						? route.fulfill({
								status: 422,
								json: {
									kind: 'validation',
									field_errors: [{ field: 'configuration', message: '作成できません（E2E）' }]
								}
							})
						: route.fallback()
			);
			await page.getByRole('button', { name: button, exact: true }).first().click();
			const wizard = page.getByRole('dialog', { name: '新規作成', exact: true });
			await wizard.locator(input).fill(NEW_NAME);
			await wizard.getByRole('button', { name: '次へ', exact: true }).click();
			if (input === '#group-name') {
				await wizard.getByLabel('PLC接続').selectOption(String(connId));
			} else {
				await wizard.getByLabel('ホスト').fill('127.0.0.1');
			}
			await wizard.getByRole('button', { name: '次へ', exact: true }).click();
			await wizard.getByRole('button', { name: '作成', exact: true }).click();
			await expect(wizard.getByRole('alert')).toHaveText('作成できません（E2E）');
			await wizard.getByRole('button', { name: '戻る' }).click();
			await wizard.getByRole('button', { name: '戻る' }).click();
			await expect(wizard.locator(input)).toHaveValue(NEW_NAME);
			await page.unrouteAll();
		}
	});
});
