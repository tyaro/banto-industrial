/**
 * 1 件の追加・編集と、一括の有効/無効・移動: 新しくほかのアプリから書けるようになるタグが
 * あるときだけ、保存の前に確認する（docs/simple-tag-setup-design.md §4.5）。普通の追加は、
 * フォームに出している経路のとおりなら確認を挟まない。
 * 前提データは REST で作る（`simulation: true`、実 PLC 不要）。
 */
import { expect, test, type Locator, type Page } from '@playwright/test';
import { CSRF_HEADERS, fetchAuthToken, injectAuthToken } from './banto-hub-auth';
import { cleanupFixtures } from './banto-hub-fixture-cleanup';

const CONN = 'e2e-saveconf-conn';
const OPEN = 'e2e-saveconf-open';
const CLOSED = 'e2e-saveconf-closed';
const FIXTURES = { groupNames: [OPEN, CLOSED], connectionNames: [CONN] };
const REFUSED = '書けるようになるタグか、公開の設定が変わりました';
const ALL_ROUTES = { rest: true, grpc: true, mcp: true, mqtt: true, opcua: true };
const REST_ONLY = { ...ALL_ROUTES, grpc: false, mcp: false };

interface TagRow {
	id: number;
	name: string;
	address: string;
	collectionGroupId: number;
	enabled: boolean;
	revision: number;
}

test.describe.serial('banto-hub タグの保存: 新しく書けるようになるときの確認', () => {
	let page: Page;
	let headers: Record<string, string>;
	let openId: number;
	let closedId: number;

	const dialog = () =>
		page.getByRole('alertdialog', { name: 'ほかのアプリから書けるようになります' });
	const routes = (scope: Locator) => scope.getByTestId('tag-write-routes');
	const button = (scope: Locator, name: string) => scope.getByRole('button', { name, exact: true });

	async function create(path: string, data: object): Promise<number> {
		const res = await page.request.post(path, { headers, data });
		expect(res.ok(), await res.text()).toBe(true);
		return ((await res.json()) as { id: number }).id;
	}

	const createTag = (name: string, address: string, collectionGroupId: number) =>
		create('/api/tags', {
			name,
			collectionGroupId,
			address,
			dataType: 'u16',
			decimals: 0,
			enabled: true,
			tagKind: 'plc'
		});

	async function tag(name: string): Promise<TagRow | undefined> {
		const res = await page.request.get('/api/tags', { headers });
		return ((await res.json()) as TagRow[]).find((t) => t.name === name);
	}

	/** 画面を通さずにグループの公開を変える。 */
	async function publish(settings: typeof ALL_ROUTES): Promise<void> {
		const res = await page.request.put(`/api/collection-groups/${openId}/publication`, {
			headers,
			data: settings
		});
		expect(res.ok(), await res.text()).toBe(true);
	}

	/** 画面を通さずにグループの書込みの許可を変える。 */
	async function permit(groupId: number, writable: boolean): Promise<void> {
		const path = `/api/collection-groups/${groupId}/write-permission`;
		const shown = (await (await page.request.get(path, { headers })).json()) as {
			confirmation: string;
		};
		const res = await page.request.put(path, {
			headers: { ...headers, 'X-Banto-Expected-Write-Permission': shown.confirmation },
			data: { writable }
		});
		expect(res.ok(), await res.text()).toBe(true);
	}

	async function openCreate(group: string): Promise<Locator> {
		await page.goto('/tags');
		await page
			.getByRole('treeitem')
			.filter({ hasText: group })
			.filter({ hasNotText: CONN })
			.first()
			.click();
		await page.getByRole('button', { name: 'タグを追加' }).click();
		return page.getByRole('complementary', { name: '新規作成' });
	}

	async function openEdit(name: string): Promise<Locator> {
		await page.goto('/tags');
		await page.getByPlaceholder('名前・アドレスで検索').fill(name);
		await page.getByRole('gridcell', { name, exact: true }).click();
		return page.getByRole('complementary', { name: `${name} を編集` });
	}

	async function openBulk(names: string[], search: string, action: string): Promise<Locator> {
		await page.goto('/tags');
		await page.getByPlaceholder('名前・アドレスで検索').fill(search);
		await page.getByTestId('tag-selection-mode-toggle').click();
		for (const name of names) await page.getByRole('gridcell', { name, exact: true }).click();
		await page.getByTestId(`tag-bulk-${action}-open`).click();
		return page.getByTestId('tag-bulk-confirm-panel');
	}

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage();
		await page.goto('/login');
		const token = await fetchAuthToken(page.request);
		await injectAuthToken(page, token);
		headers = { ...CSRF_HEADERS, Authorization: `Bearer ${token}` };
		await cleanupFixtures(page.request, headers, FIXTURES);
		const connId = await create('/api/plc-connections', {
			name: CONN,
			protocol: 'modbus-tcp',
			enabled: true,
			simulation: true,
			settings: { host: '127.0.0.1', port: 502, unit_id: 1 }
		});
		const group = { plcConnectionId: connId, periodMs: 1000, enabled: true };
		openId = await create('/api/collection-groups', { ...group, name: OPEN });
		closedId = await create('/api/collection-groups', { ...group, name: CLOSED, writable: false });
		await createTag('sc_move', '40001', closedId);
		await createTag('sc_bulk1', '40002', closedId);
		await createTag('sc_bulk2', '40003', closedId);
	});

	test.afterAll(async () => {
		await cleanupFixtures(page.request, headers, FIXTURES);
		await page.close();
	});

	test('1. 許可したグループへの追加は、フォームに経路を出し、確認なしで保存できる', async () => {
		const pane = await openCreate(OPEN);
		await expect(routes(pane)).toContainText('REST・gRPC・MCP');
		await pane.getByLabel('名前').fill('sc_add1');
		await pane.getByLabel('アドレス').fill('40101');
		const saved = page.waitForRequest(
			(r) => r.method() === 'POST' && new URL(r.url()).pathname === '/api/tags'
		);
		await button(pane, '保存して次を追加').click();
		expect((await saved).headers()['x-banto-expected-write-permission']).toMatch(/^[0-9a-f]{64}$/);
		await expect(page.getByText('作成しました')).toBeVisible();
		await expect(pane.getByLabel('名前')).toHaveValue('');
		await expect(dialog()).toHaveCount(0);

		// 続けて、番地の解析を待たずに Enter で保存しても確認を挟まない。
		await pane.getByLabel('名前').fill('sc_add2');
		await pane.getByLabel('アドレス').fill('40102');
		await pane.getByLabel('アドレス').press('Enter');
		await expect.poll(() => tag('sc_add2')).toBeTruthy();
		expect(await tag('sc_add1')).toBeTruthy();

		// 読み取り専用の番地では、解析が済むと経路を出さない。
		await pane.getByLabel('アドレス').fill('30001');
		await expect(routes(pane)).toHaveCount(0);
	});

	test('2. 書けないグループでは経路を出さない。複製でグループを替えると読み直す', async () => {
		const closed = await openCreate(CLOSED);
		await closed.getByLabel('名前').fill('sc_closed');
		await closed.getByLabel('アドレス').fill('40103');
		await expect(closed.locator('.confirm-panel')).toContainText('不許可');
		await expect(routes(closed)).toHaveCount(0);
		await button(closed, '保存して閉じる').click();
		await expect.poll(() => tag('sc_closed')).toBeTruthy();

		await publish(REST_ONLY);
		const edit = await openEdit('sc_closed');
		await button(edit, 'このタグを複製').click();

		const pane = page.getByRole('complementary', { name: '新規作成' });
		await expect(routes(pane)).toHaveCount(0);
		await pane.getByLabel('収集グループ').selectOption(String(openId));
		await expect(routes(pane)).toContainText('REST');
		await expect(routes(pane)).not.toContainText('MCP');
		await pane.getByLabel('収集グループ').selectOption(String(closedId));
		await expect(routes(pane)).toHaveCount(0);
		await publish(ALL_ROUTES);
	});

	test('3. フォームを開いた後に書けるようになったら確認する。やめると何も保存せず入力を残す', async () => {
		const pane = await openCreate(CLOSED);
		await pane.getByLabel('名前').fill('sc_late');
		await pane.getByLabel('アドレス').fill('40104');
		await expect(pane.locator('.confirm-panel')).toContainText('不許可');
		await permit(closedId, true);

		const save = button(pane, '保存して閉じる');
		await save.click();
		await expect(dialog()).toContainText('対象のタグ 1 件');
		await expect(dialog()).toContainText(`${CONN}.${CLOSED}`);
		await expect(dialog()).toContainText('sc_late');
		await expect(dialog()).toContainText('REST・gRPC・MCP');
		await button(dialog(), 'キャンセル').click();
		await expect(dialog()).toHaveCount(0);
		await expect(save).toBeFocused();
		await expect(pane.getByLabel('名前')).toHaveValue('sc_late');
		await expect(pane.getByLabel('アドレス')).toHaveValue('40104');
		expect(await tag('sc_late')).toBeUndefined();

		await save.click();
		await button(dialog(), '保存').click();
		await expect(pane).toBeHidden();
		expect((await tag('sc_late'))?.collectionGroupId).toBe(closedId);
		await permit(closedId, false);
	});

	test('4. フォームに出していた経路より増えたときも確認する', async () => {
		await publish(REST_ONLY);
		const pane = await openCreate(OPEN);
		await expect(routes(pane)).toContainText('REST');
		await expect(routes(pane)).not.toContainText('MCP');
		await pane.getByLabel('名前').fill('sc_routes');
		await pane.getByLabel('アドレス').fill('40105');
		await publish(ALL_ROUTES);
		await button(pane, '保存して閉じる').click();
		await expect(dialog()).toContainText('REST・gRPC・MCP');

		// 確認を出している間にまた変わると、断られる。フォームの経路も読み直す。
		await publish(REST_ONLY);
		await button(dialog(), '保存').click();
		await expect(page.getByText(REFUSED)).toBeVisible();
		expect(await tag('sc_routes')).toBeUndefined();
		await expect(pane.getByLabel('名前')).toHaveValue('sc_routes');
		await button(pane, '保存して閉じる').click();
		await expect(pane).toBeHidden();
		expect(await tag('sc_routes')).toBeTruthy();
		await publish(ALL_ROUTES);
	});

	test('5. 編集での移動: 確認の間に公開が変わると断られ、もう一度で保存できる', async () => {
		const before = await tag('sc_move');
		const pane = await openEdit('sc_move');
		await pane.getByLabel('収集グループ').selectOption(String(openId));
		await button(pane, '保存').click();
		await expect(dialog()).toContainText(`${CONN}.${OPEN}`);
		await expect(dialog()).toContainText('sc_move');
		await expect(dialog()).toContainText('REST・gRPC・MCP');

		await publish(REST_ONLY);
		await button(dialog(), '保存').click();
		await expect(page.getByText(REFUSED)).toBeVisible();
		await expect(dialog()).toHaveCount(0);
		await expect(pane.getByLabel('収集グループ')).toHaveValue(String(openId));
		expect(await tag('sc_move')).toEqual(before);

		await button(pane, '保存').click();
		await expect(dialog()).toContainText('公開中の経路: REST');
		await expect(dialog()).not.toContainText('MCP');
		await button(dialog(), '保存').click();
		await expect(page.getByText('更新しました')).toBeVisible();
		expect((await tag('sc_move'))?.collectionGroupId).toBe(openId);
		await publish(ALL_ROUTES);
	});

	test('6. 一括の移動: 確認の間に公開が変わると断られ、もう一度で反映できる', async () => {
		const names = ['sc_bulk1', 'sc_bulk2'];
		const before = [await tag(names[0]), await tag(names[1])];
		const panel = await openBulk(names, 'sc_bulk', 'move');
		await panel.getByTestId('tag-bulk-target-group').selectOption(String(openId));
		const apply = page.getByTestId('tag-bulk-apply');
		await apply.click();
		await expect(dialog()).toContainText('対象のタグ 2 件');
		await expect(dialog()).toContainText('sc_bulk1、sc_bulk2');
		await button(dialog(), 'キャンセル').click();
		await expect(dialog()).toHaveCount(0);
		await expect(apply).toBeFocused();
		await expect(page.getByTestId('tag-bulk-bar')).toContainText('選択 2 件');

		await apply.click();
		await expect(dialog()).toContainText('REST・gRPC・MCP');
		await publish(REST_ONLY);
		await button(dialog(), '保存').click();
		await expect(page.getByText(REFUSED)).toBeVisible();
		await expect(page.getByTestId('tag-bulk-bar')).toContainText('選択 2 件');
		await expect(panel.getByTestId('tag-bulk-target-group')).toHaveValue(String(openId));
		expect([await tag(names[0]), await tag(names[1])]).toEqual(before);

		await apply.click();
		await button(dialog(), '保存').click();
		await expect(page.getByText('選択した2件を一括反映しました')).toBeVisible();
		expect((await tag('sc_bulk2'))?.collectionGroupId).toBe(openId);
		await publish(ALL_ROUTES);
	});

	test('7. 書けるタグの番地の変更・無効化・有効化では確認しない', async () => {
		const pane = await openEdit('sc_move');
		await pane.getByLabel('アドレス').fill('40201');
		await button(pane, '保存').click();
		await expect(page.getByText('更新しました')).toBeVisible();
		expect((await tag('sc_move'))?.address).toBe('400201');

		for (const [action, enabled] of [
			['disable', false],
			['enable', true]
		] as const) {
			await openBulk(['sc_bulk1', 'sc_bulk2'], 'sc_bulk', action);
			await page.getByTestId('tag-bulk-apply').click();
			await expect(page.getByText('選択した2件を一括反映しました')).toBeVisible();
			expect((await tag('sc_bulk1'))?.enabled).toBe(enabled);
		}
	});

	test('8. 名前の重複は、確認も保存もせず名前の欄に出す', async () => {
		const pane = await openCreate(OPEN);
		await pane.getByLabel('名前').fill('sc_move');
		await pane.getByLabel('アドレス').fill('40106');
		await button(pane, '保存して閉じる').click();
		await expect(pane.locator('#tag-name-err')).toContainText('既に使用されています');
		await expect(dialog()).toHaveCount(0);

		await openEdit('sc_bulk1');
		const edit = page.getByRole('complementary', { name: 'sc_bulk1 を編集' });
		await edit.getByLabel('名前').fill('sc_bulk2');
		await button(edit, '保存').click();
		await expect(edit.locator('#tag-name-err')).toContainText('既に使用されています');
	});
});
