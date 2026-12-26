/**
 * #1199: 狭幅・拡大表示の 3 ペイン（「記録」と「表示グループ」）の画面の問題の回帰試験。
 *
 * 1. 125% 相当（1093×614）で右ペインを開いても、ペンの名前と状態の札が読める。
 * 2. 900px 以下で右のドロワーを Esc・幕で閉じても、同じ行・「追加」ボタンで開き直せて、
 *    入力が残る（破棄の確認でキャンセルしたときも戻れる）。
 * 3. 格子の見出し行がドロワーの上に描かれない。
 * 4. ドロワーを開いた直後のフォーカスはドロワーの中で、閉じるボタンは 1 つ。
 *
 * フィクスチャは REST で作り、接続は `enabled: false`（収集の対象にならない）。
 * 既定のナビ（メニューバー）を使う。管理者は `create-admin` で作られたもの。
 */
import { expect, test, type APIRequestContext, type Locator, type Page } from '@playwright/test';
import { penPane } from './display-groups-page';
import { detailPane, recordList, recordTreePane, TREE_PANE_LABEL } from './records-page';

const ADMIN_USERNAME = 'e2e-admin';
const ADMIN_PASSWORD = 'E2eAdminPass1';
const CONNECTION_NAME = 'E2E-NW-PLC';
const COLLECTION_GROUP_NAME = 'E2E-NW-収集';
const TAG_A = 'E2E-NW-充填タンク液面A';
const TAG_B = 'E2E-NW-充填タンク液面B';
const GROUP_NAME = 'E2E-NW-ライン';

const NARROW = { width: 800, height: 600 };
/** 1366×768 の 125% 表示に相当する CSS の寸法。 */
const ZOOM125 = { width: 1093, height: 614 };

type Headers = Record<string, string>;

async function apiHeaders(request: APIRequestContext): Promise<Headers> {
	const base = { 'X-Banto-Client': 'banto' };
	const res = await request.post('/api/auth/login', {
		headers: base,
		data: { username: ADMIN_USERNAME, password: ADMIN_PASSWORD }
	});
	const { token } = (await res.json()) as { token: string };
	return { ...base, Authorization: `Bearer ${token}` };
}

async function create(
	request: APIRequestContext,
	headers: Headers,
	url: string,
	data: unknown
): Promise<number> {
	const res = await request.post(url, { headers, data });
	expect(res.ok(), `POST ${url}: ${await res.text()}`).toBe(true);
	return ((await res.json()) as { id: number }).id;
}

async function cleanup(request: APIRequestContext, headers: Headers): Promise<void> {
	for (const [url, names] of [
		['/api/display-groups', [GROUP_NAME]],
		['/api/tags', [TAG_A, TAG_B]],
		['/api/collection-groups', [COLLECTION_GROUP_NAME]],
		['/api/plc-connections', [CONNECTION_NAME]]
	] as const) {
		const rows = (await (await request.get(url, { headers })).json()) as {
			id: number;
			name: string;
		}[];
		for (const row of rows.filter((r) => (names as readonly string[]).includes(r.name))) {
			await request.delete(`${url}/${row.id}`, { headers });
		}
	}
}

/** 右のドロワー（狭幅の `ThreePaneLayout` の右の枠）。 */
function rightDrawer(page: Page): Locator {
	return page.locator('aside.three-pane__side--right');
}

function focusInside(pane: Locator): Promise<boolean> {
	return pane.evaluate((el) => el.contains(document.activeElement));
}

async function expectOpenDrawer(page: Page): Promise<Locator> {
	const drawer = rightDrawer(page);
	await expect(drawer).toBeVisible();
	await expect(drawer).toHaveClass(/is-open/);
	return drawer;
}

async function closeWithEscape(page: Page): Promise<void> {
	await page.keyboard.press('Escape');
	await expect(rightDrawer(page)).toBeHidden();
}

/**
 * 格子の見出し行とドロワーが重なる点で、手前に描かれているのがドロワーかを返す。
 * 背後は `inert` なので `elementFromPoint` はそのままでは素通りする。`inert` と幕を外して
 * 重なり順だけを調べる（このあと画面は読み直す）。
 */
async function drawerPaintsOverHeader(page: Page, side: 'left' | 'right'): Promise<boolean> {
	await page.waitForFunction(
		(name) =>
			document
				.querySelector(`aside.three-pane__side--${name}`)!
				.getAnimations()
				.every((a) => a.playState === 'finished'),
		side
	);
	return page.evaluate((name) => {
		const drawer = document.querySelector<HTMLElement>(`aside.three-pane__side--${name}`)!;
		const header = document.querySelector<HTMLElement>('[data-testid="record-list"] .header-row')!;
		document.querySelector<HTMLElement>('.three-pane__center')!.inert = false;
		document.querySelector<HTMLElement>('[data-three-pane-scrim]')?.remove();
		const d = drawer.getBoundingClientRect();
		const h = header.getBoundingClientRect();
		const left = Math.max(d.left, h.left);
		const right = Math.min(d.right, h.right);
		if (right - left < 10) throw new Error('見出し行とドロワーが重なっていません');
		const y = h.top + h.height / 2;
		return [0.1, 0.5, 0.9].every((r) =>
			drawer.contains(document.elementFromPoint(left + (right - left) * r, y))
		);
	}, side);
}

test.describe.serial('chronogazer 狭幅の 3 ペイン（#1199）', () => {
	let page: Page;
	let headers: Headers;
	let collectionGroupId: number;
	let displayGroupId: number;

	const openRecords = async (): Promise<void> => {
		await page.setViewportSize(NARROW);
		await page.goto(`/tags?target=group:${collectionGroupId}`);
		await expect(recordList(page).getByRole('gridcell', { name: TAG_A })).toBeVisible();
	};
	const row = (name: string): Locator => recordList(page).getByRole('gridcell', { name });

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage();
		headers = await apiHeaders(page.request);
		await cleanup(page.request, headers);
		const connectionId = await create(page.request, headers, '/api/plc-connections', {
			name: CONNECTION_NAME,
			protocol: 'modbus-tcp',
			enabled: false,
			settings: { host: '127.0.0.1', port: 502, unit_id: 1 }
		});
		collectionGroupId = await create(page.request, headers, '/api/collection-groups', {
			name: COLLECTION_GROUP_NAME,
			plcConnectionId: connectionId,
			periodMs: 1000,
			enabled: true
		});
		const tagIds: number[] = [];
		for (const [name, address] of [
			[TAG_A, '40001'],
			[TAG_B, '40002']
		]) {
			tagIds.push(
				await create(page.request, headers, '/api/tags', {
					name,
					collectionGroupId,
					address,
					dataType: 'u16',
					decimals: 0,
					enabled: true
				})
			);
		}
		displayGroupId = await create(page.request, headers, '/api/display-groups', {
			name: GROUP_NAME,
			kind: 'trend',
			pens: tagIds.map((tagId) => ({ tagId }))
		});

		await page.goto('/login');
		await page.getByLabel('ユーザー名').fill(ADMIN_USERNAME);
		await page.getByLabel('パスワード').fill(ADMIN_PASSWORD);
		await page.getByRole('button', { name: 'ログイン' }).click();
		await expect(page).toHaveURL(/\/monitor$/);
	});

	test.afterAll(async () => {
		try {
			await cleanup(page.request, headers);
		} finally {
			await page.close();
		}
	});

	test('1. 125% 相当で右ペインを開いても、ペンの名前と状態の札が読める', async () => {
		for (const size of [ZOOM125, { width: 533, height: 400 }]) {
			await page.setViewportSize(size);
			await page.goto(`/groups?group=${displayGroupId}`);
			await page.getByTestId('display-group-pen-1').click();
			await expect(penPane(page)).toBeVisible();
			const pen = page.getByTestId('display-group-pen-1');
			const name = pen.locator('.pen-name');
			const badge = pen.getByTestId('pen-apply-state');
			await expect(badge).toBeVisible();
			const nameBox = (await name.boundingBox())!;
			expect(nameBox.width, `名前の幅 ${size.width}`).toBeGreaterThanOrEqual(80);
			// 札が行の中に収まり、切れていない。
			const badgeBox = (await badge.boundingBox())!;
			const penBox = (await pen.boundingBox())!;
			expect(badgeBox.x + badgeBox.width).toBeLessThanOrEqual(penBox.x + penBox.width);
			expect(badgeBox.y + badgeBox.height).toBeLessThanOrEqual(penBox.y + penBox.height);
			expect(await badge.evaluate((el) => el.scrollWidth <= el.clientWidth + 1)).toBe(true);
		}
	});

	test('2. 開いた直後のフォーカスはドロワーの中、閉じるボタンは 1 つ、閉じると行へ戻る', async () => {
		await openRecords();
		await row(TAG_A).click();
		let drawer = await expectOpenDrawer(page);
		await expect.poll(() => focusInside(drawer)).toBe(true);
		await expect(drawer.getByRole('button', { name: '閉じる' })).toHaveCount(1);
		await closeWithEscape(page);
		await expect.poll(() => focusInside(recordList(page))).toBe(true);

		await page.goto(`/groups?group=${displayGroupId}`);
		const pen = page.getByTestId('display-group-pen-1');
		await pen.click();
		drawer = await expectOpenDrawer(page);
		await expect.poll(() => focusInside(drawer)).toBe(true);
		await expect(drawer.getByRole('button', { name: '閉じる' })).toHaveCount(1);
		await closeWithEscape(page);
		await expect(pen).toBeFocused();
		// 閉じた後、同じ行で開き直せる。
		await pen.click();
		await expectOpenDrawer(page);
	});

	test('3. Esc・幕で閉じても同じ行で開き直せて、入力が残る。破棄のキャンセルでも戻れる', async () => {
		await openRecords();
		await row(TAG_A).click();
		await expectOpenDrawer(page);
		const name = detailPane(page).getByLabel('名前').first();
		await name.fill('書きかけ');

		await closeWithEscape(page);
		await row(TAG_A).click();
		await expectOpenDrawer(page);
		await expect(name).toHaveValue('書きかけ');

		// 中央の帯の右の切り替えボタンでも開き直せる。
		await closeWithEscape(page);
		await page.locator('.three-pane__band button').last().click();
		await expectOpenDrawer(page);
		await expect(name).toHaveValue('書きかけ');

		// 幕（ドロワーの左の外）を押して閉じる。
		await page.locator('[data-three-pane-scrim]').click({ position: { x: 5, y: 200 } });
		await expect(rightDrawer(page)).toBeHidden();
		const messages: string[] = [];
		page.once('dialog', (dialog) => {
			messages.push(dialog.message());
			void dialog.dismiss();
		});
		await row(TAG_B).click();
		await expectOpenDrawer(page);
		expect(messages).toHaveLength(1);
		await expect(name).toHaveValue('書きかけ');
	});

	test('4. 「追加」ボタンでも、閉じた作成フォームに戻れる', async () => {
		await openRecords();
		const addTag = page
			.locator('.list-pane .toolbar')
			.getByRole('button', { name: '記録項目を追加' });
		await addTag.click();
		await expectOpenDrawer(page);
		const name = detailPane(page).getByLabel('名前').first();
		await name.fill('書きかけ');
		await closeWithEscape(page);
		await addTag.click();
		await expectOpenDrawer(page);
		await expect(name).toHaveValue('書きかけ');

		for (const label of ['接続先を追加', '収集グループを追加']) {
			await openRecords();
			const press = async (): Promise<void> => {
				await page.locator(`button[aria-label="${TREE_PANE_LABEL}"]`).click();
				await recordTreePane(page).getByRole('button', { name: label }).click();
			};
			await press();
			let drawer = await expectOpenDrawer(page);
			await expect.poll(() => focusInside(drawer)).toBe(true);
			await name.fill('書きかけ');
			await closeWithEscape(page);
			await press();
			drawer = await expectOpenDrawer(page);
			await expect.poll(() => focusInside(drawer)).toBe(true);
			await expect(name).toHaveValue('書きかけ');
		}
	});

	test('5. 格子の見出し行はドロワーの下に描かれる（左右とも）', async () => {
		await openRecords();
		await row(TAG_A).click();
		await expectOpenDrawer(page);
		expect(await drawerPaintsOverHeader(page, 'right')).toBe(true);

		await openRecords();
		await page.locator(`button[aria-label="${TREE_PANE_LABEL}"]`).click();
		await expect(recordTreePane(page)).toBeVisible();
		expect(await drawerPaintsOverHeader(page, 'left')).toBe(true);
	});
});
