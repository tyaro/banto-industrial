/**
 * タグ複製（T18-3a、docs/hub/banto-hub-t18-design.md「T18-3a タグ複製」、
 * TAG-UX-D 前半「『このタグを複製』、型/単位/スケーリング/しきい値を引継ぎ
 * 名前とアドレスのみ変更する」）の実 DOM 受け入れテスト。
 *
 * `banto-hub-tags-form.spec.ts`/`banto-hub-tags-revision.spec.ts` と同じ
 * パターン: 別 `describe.serial` ブロック（別 `page`）、認証・前提データ
 * （PLC接続・収集グループ・複製元タグ）は `page.request` で直接 REST を
 * 叩いて作る（実 PLC/実ネットワークへは繋がない — `simulation: true`）。
 * 共有 DB を壊さないよう固定名は `RUN_ID` で一意化し、失敗テストの
 * リトライで `beforeAll` が再走したときのための冪等掃除を持つ
 * （`banto-hub-tags-revision.spec.ts` の `cleanupExistingFixtures` と同型）。
 */
import { expect, test, type APIRequestContext, type Locator, type Page } from '@playwright/test';
import { CSRF_HEADERS, fetchAuthToken, injectAuthToken } from './banto-hub-auth';

const RUN_ID = Date.now();
const CONNECTION_NAME = `e2e-dup-plc-${RUN_ID}`;
const GROUP_NAME = `e2e-dup-group-${RUN_ID}`;
const CLOSED_GROUP_NAME = `e2e-dup-closed-${RUN_ID}`;
const CLOSED_TAG_NAME = `e2e-dup-closed-src-${RUN_ID}`;
const SOURCE_TAG_NAME = `e2e-dup-src-${RUN_ID}`;
const DUPLICATE_TAG_NAME = `${SOURCE_TAG_NAME}_copy`;
const SOURCE_ADDRESS = '40001';
const DUPLICATE_ADDRESS = '40011';
// 保存時にドライバの正規形（Modbus は常に 6 桁）へ直る（R2b-2b）。入力は
// 5 桁のまま、保存される値は 6 桁、を確かめる。
const SOURCE_ADDRESS_STORED = '400001';
const DUPLICATE_ADDRESS_STORED = '400011';
const SOURCE_UNIT = '℃';

interface TagResponse {
	id: number;
	name: string;
	address: string;
	unit: string | null;
	collectionGroupId: number;
	writable: boolean;
}

/**
 * この spec が使う固定名の PLC接続・収集グループ・配下タグを、存在すれば
 * 掃除する（`plc_connections`/`collection_groups` は `name` UNIQUE のため、
 * 失敗リトライで `beforeAll` が再走すると同名 POST が UNIQUE 違反で落ちる -
 * `banto-hub-tags-revision.spec.ts` と同じ理由）。FK は RESTRICT なので
 * 削除順は タグ → グループ → 接続。
 */
async function cleanupExistingFixtures(
	request: APIRequestContext,
	headers: Record<string, string>
): Promise<void> {
	const groupsRes = await request.get('/api/collection-groups', { headers });
	if (groupsRes.ok()) {
		const groups = (await groupsRes.json()) as Array<{ id: number; name: string }>;
		for (const existingGroup of groups.filter((g) =>
			[GROUP_NAME, CLOSED_GROUP_NAME].includes(g.name)
		)) {
			const tagsRes = await request.get('/api/tags', { headers });
			if (tagsRes.ok()) {
				const tags = (await tagsRes.json()) as Array<{ id: number; collectionGroupId: number }>;
				for (const tag of tags.filter((t) => t.collectionGroupId === existingGroup.id)) {
					await request.delete(`/api/tags/${tag.id}`, { headers });
				}
			}
			await request.delete(`/api/collection-groups/${existingGroup.id}`, { headers });
		}
	}
	const connectionsRes = await request.get('/api/plc-connections', { headers });
	if (connectionsRes.ok()) {
		const connections = (await connectionsRes.json()) as Array<{ id: number; name: string }>;
		const existingConnection = connections.find((c) => c.name === CONNECTION_NAME);
		if (existingConnection) {
			await request.delete(`/api/plc-connections/${existingConnection.id}`, { headers });
		}
	}
}

test.describe.serial('banto-hub タグ複製 (T18-3a)', () => {
	let page: Page;
	let authedHeaders: Record<string, string>;
	let groupId: number;
	let sourceTagId: number;

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage();
		await page.goto('/login');

		const token = await fetchAuthToken(page.request);
		await injectAuthToken(page, token);
		authedHeaders = { ...CSRF_HEADERS, Authorization: `Bearer ${token}` };

		await cleanupExistingFixtures(page.request, authedHeaders);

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
		const connection = (await connectionRes.json()) as { id: number };

		const groupRes = await page.request.post('/api/collection-groups', {
			headers: authedHeaders,
			data: { name: GROUP_NAME, plcConnectionId: connection.id, periodMs: 1000, enabled: true }
		});
		expect(groupRes.ok()).toBe(true);
		const group = (await groupRes.json()) as { id: number };
		groupId = group.id;

		// 複製元タグ: 型/単位/小数桁を持たせ、複製で引き継がれることを確認できる
		// ようにする（modbus-tcp 配下なので Modbus 参照番号形式のアドレス）。
		const tagRes = await page.request.post('/api/tags', {
			headers: authedHeaders,
			data: {
				name: SOURCE_TAG_NAME,
				collectionGroupId: group.id,
				address: SOURCE_ADDRESS,
				dataType: 'i16',
				decimals: 0,
				unit: SOURCE_UNIT,
				enabled: true,
				tagKind: 'plc'
			}
		});
		expect(tagRes.ok()).toBe(true);
		const tag = (await tagRes.json()) as TagResponse;
		sourceTagId = tag.id;
	});

	test.afterAll(async () => {
		// 共有 DB を成長させない（後続 spec が仮想化グリッドで自分の行を
		// 見失わないよう、作った接続/グループ/タグは実行後に片付ける）。
		await cleanupExistingFixtures(page.request, authedHeaders);
		await page.close();
	});

	test('1. 複製ボタンで create Drawer に切替わり、名前が _copy・アドレス空・差分パネルが出る', async () => {
		await page.goto('/tags');
		// 共有 DB には他 spec のタグも並ぶため、検索で複製元1件へ絞ってから開く。
		await page.getByPlaceholder('名前・アドレスで検索').fill(SOURCE_TAG_NAME);
		await page.getByRole('gridcell', { name: SOURCE_TAG_NAME, exact: true }).click();

		// #375: 編集・連続登録は非モーダルの右ペイン（`<aside aria-label>` =
		// role `complementary`）になったため `role="dialog"` では取れない。
		// アクセシブル名（`… を編集`/`連続登録`）は Drawer 時代と同じ。
		const editDrawer = page.getByRole('complementary', { name: `${SOURCE_TAG_NAME} を編集` });
		await expect(editDrawer).toBeVisible();
		await editDrawer.getByTestId('tag-duplicate-button').click();

		// 複製は「新規作成」（create Drawer）へ切り替わる。
		// #342 段階C: 新規作成フォームも広幅では非モーダルの右ペイン
		// （`<aside aria-label>` = role `complementary`）へ移った（#375 の編集
		// ペインと同じ型）ため `role="dialog"` では取れない。アクセシブル名
		// （`新規作成`）は Modal 時代と同じ。
		const createDrawer = page.getByRole('complementary', { name: '新規作成' });
		await expect(createDrawer).toBeVisible();
		// 名前は衝突しない複製名（`{元名}_copy`）、アドレスは空。
		await expect(createDrawer.getByLabel('名前')).toHaveValue(DUPLICATE_TAG_NAME);
		await expect(createDrawer.getByLabel('アドレス')).toHaveValue('');
		// 単位（複製元 ℃）は引き継がれている。
		await expect(createDrawer.getByLabel('単位')).toHaveValue(SOURCE_UNIT);
		// 複製元との差分パネル。
		await expect(createDrawer.getByRole('heading', { name: '複製元との差分' })).toBeVisible();
	});

	test('2. アドレスを入れて登録すると複製タグが増え、複製元は上書きされない', async () => {
		const createDrawer = page.getByRole('complementary', { name: '新規作成' });
		await createDrawer.getByLabel('アドレス').fill(DUPLICATE_ADDRESS);
		await createDrawer.getByRole('button', { name: '保存して閉じる' }).click();

		await expect(page.getByText('作成しました')).toBeVisible();
		await expect(createDrawer).toBeHidden();

		const tagsRes = await page.request.get('/api/tags', { headers: authedHeaders });
		expect(tagsRes.ok()).toBe(true);
		const tags = (await tagsRes.json()) as TagResponse[];

		// 複製タグ: 新アドレスを持ち、単位/グループは複製元から引き継ぐ。
		const duplicated = tags.filter((t) => t.name === DUPLICATE_TAG_NAME);
		expect(duplicated).toHaveLength(1);
		expect(duplicated[0].collectionGroupId).toBe(groupId);
		expect(duplicated[0].unit).toBe(SOURCE_UNIT);
		expect(duplicated[0].address).toBe(DUPLICATE_ADDRESS_STORED);

		// 複製元は不変（新規 POST 経路なので上書きされない）。
		const source = tags.find((t) => t.id === sourceTagId);
		expect(source).toBeDefined();
		expect(source?.name).toBe(SOURCE_TAG_NAME);
		expect(source?.address).toBe(SOURCE_ADDRESS_STORED);
		expect(source?.unit).toBe(SOURCE_UNIT);
		// 複製元と同名のタグは依然1件だけ（複製で名前が衝突していない）。
		expect(tags.filter((t) => t.name === SOURCE_TAG_NAME)).toHaveLength(1);
		// 書込みを許可しているグループの、書ける番地への写しは書ける。
		expect(duplicated[0].writable).toBe(true);
	});

	/** 一覧から `sourceName` を開いて複製し、名前・番地を入れた状態の新規作成ペインを返す。 */
	async function openDuplicate(sourceName: string, name: string, address: string) {
		await page.goto('/tags');
		await page.getByPlaceholder('名前・アドレスで検索').fill(sourceName);
		await page.getByRole('gridcell', { name: sourceName, exact: true }).click();
		await page
			.getByRole('complementary', { name: `${sourceName} を編集` })
			.getByTestId('tag-duplicate-button')
			.click();
		const create = page.getByRole('complementary', { name: '新規作成' });
		await create.getByLabel('名前').fill(name);
		await create.getByLabel('アドレス').fill(address);
		return create;
	}

	async function saveAndReadWritable(create: Locator, name: string): Promise<boolean | undefined> {
		await create.getByRole('button', { name: '保存して閉じる' }).click();
		await expect(create).toBeHidden();
		const tagsRes = await page.request.get('/api/tags', { headers: authedHeaders });
		expect(tagsRes.ok()).toBe(true);
		return ((await tagsRes.json()) as TagResponse[]).find((t) => t.name === name)?.writable;
	}

	test('3. 読み取り専用の番地へ複製したタグは書けない', async () => {
		const name = `${SOURCE_TAG_NAME}_ro`;
		const create = await openDuplicate(SOURCE_TAG_NAME, name, '30001');
		await expect(create.getByTestId('tag-duplicate-becomes-writable')).toHaveCount(0);
		expect(await saveAndReadWritable(create, name)).toBe(false);
	});

	test('4. 書込みを許可していないグループから、許可のあるグループへの複製は書ける', async () => {
		const groupsRes = await page.request.get('/api/collection-groups', { headers: authedHeaders });
		const connectionId = (
			(await groupsRes.json()) as Array<{ id: number; plcConnectionId: number }>
		).find((g) => g.id === groupId)!.plcConnectionId;
		const closedRes = await page.request.post('/api/collection-groups', {
			headers: authedHeaders,
			data: {
				name: CLOSED_GROUP_NAME,
				plcConnectionId: connectionId,
				periodMs: 1000,
				enabled: true,
				writable: false
			}
		});
		expect(closedRes.ok()).toBe(true);
		const tagRes = await page.request.post('/api/tags', {
			headers: authedHeaders,
			data: {
				name: CLOSED_TAG_NAME,
				collectionGroupId: ((await closedRes.json()) as { id: number }).id,
				address: '40021',
				dataType: 'i16',
				decimals: 0,
				enabled: true,
				tagKind: 'plc'
			}
		});
		expect(tagRes.ok()).toBe(true);
		expect(((await tagRes.json()) as TagResponse).writable).toBe(false);

		const name = `${CLOSED_TAG_NAME}_copy`;
		const create = await openDuplicate(CLOSED_TAG_NAME, name, '40031');
		await create.locator('#tag-group').selectOption(String(groupId));
		await expect(create.getByTestId('tag-duplicate-becomes-writable')).toBeVisible();
		expect(await saveAndReadWritable(create, name)).toBe(true);
	});

	test('5. 編集の「書き込み許可」は、変えた番地の解析の結果を出す', async () => {
		const name = `${SOURCE_TAG_NAME}_edit`;
		const tagRes = await page.request.post('/api/tags', {
			headers: authedHeaders,
			data: {
				name,
				collectionGroupId: groupId,
				address: '30001',
				dataType: 'i16',
				decimals: 0,
				enabled: true,
				tagKind: 'plc'
			}
		});
		expect(tagRes.ok()).toBe(true);
		const id = ((await tagRes.json()) as TagResponse).id;

		await page.goto('/tags');
		await page.getByPlaceholder('名前・アドレスで検索').fill(name);
		await page.getByRole('gridcell', { name, exact: true }).click();
		const edit = page.getByRole('complementary', { name: `${name} を編集` });
		const permission = edit.locator('.confirm-panel dd').last();
		const address = edit.getByLabel('アドレス');

		await expect(permission).toHaveText('不許可（番地が読み取り専用）');
		await address.fill('40001');
		await expect(permission).toHaveText('許可');
		await address.fill('30001');
		await expect(permission).toHaveText('不許可（番地が読み取り専用）');
		await address.fill('40001');
		await expect(permission).toHaveText('許可');
		await address.fill('30002');
		await expect(permission).toHaveText('不許可（番地が読み取り専用）');
		await address.fill('40001');
		await expect(permission).toHaveText('許可');

		await edit.getByRole('button', { name: '保存', exact: true }).click();
		// 書けない番地から書ける番地へ変えたので、保存の前に確認が出る。
		const confirm = page.getByRole('alertdialog', { name: 'ほかのアプリから書けるようになります' });
		await expect(confirm).toContainText(name);
		await confirm.getByRole('button', { name: '保存', exact: true }).click();
		await expect(page.getByText('更新しました')).toBeVisible();
		const saved = await page.request.get(`/api/tags/${id}`, { headers: authedHeaders });
		expect(saved.ok()).toBe(true);
		expect(((await saved.json()) as TagResponse).writable).toBe(true);
		await expect(permission).toHaveText('許可');
	});
});
