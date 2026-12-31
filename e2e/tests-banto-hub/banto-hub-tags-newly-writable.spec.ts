/**
 * タグの保存の前に、新しくほかのアプリから書けるようになるタグを見せ、確認の値を付けて保存する
 * （docs/hub/hub-access-simplification-design.md §5.8）。連続登録と CSV の更新で確かめる。
 * 前提データは REST で作る（`simulation: true`、実 PLC 不要）。
 */
import { Buffer } from 'node:buffer';
import { expect, test, type Locator, type Page } from '@playwright/test';
import { CSRF_HEADERS, fetchAuthToken, injectAuthToken } from './banto-hub-auth';
import { cleanupFixtures } from './banto-hub-fixture-cleanup';

const CONN = 'e2e-newly-conn';
const OPEN = 'e2e-newly-open';
const CLOSED = 'e2e-newly-closed';
const FIXTURES = { groupNames: [OPEN, CLOSED], connectionNames: [CONN] };
const REFUSED = '書けるようになるタグか、公開の設定が変わりました';
const ALL_ROUTES = { rest: true, grpc: true, mcp: true, mqtt: true, opcua: true };

interface TagRow {
	id: number;
	name: string;
	address: string;
	collectionGroupId: number;
}

test.describe.serial('banto-hub タグ登録: 新しく書けるようになるタグの確認', () => {
	let page: Page;
	let headers: Record<string, string>;
	let openId: number;
	let closedId: number;

	const notice = (scope: Locator) =>
		scope.getByRole('region', { name: 'ほかのアプリから書けるようになるタグ' });

	async function create(path: string, data: object): Promise<number> {
		const res = await page.request.post(path, { headers, data });
		expect(res.ok(), await res.text()).toBe(true);
		return ((await res.json()) as { id: number }).id;
	}

	async function tagsOf(groupId: number): Promise<TagRow[]> {
		const res = await page.request.get('/api/tags', { headers });
		return ((await res.json()) as TagRow[]).filter((t) => t.collectionGroupId === groupId);
	}

	/** 画面を通さずにグループの公開を変える。 */
	async function publish(changes: Partial<typeof ALL_ROUTES>): Promise<void> {
		const res = await page.request.put(`/api/collection-groups/${openId}/publication`, {
			headers,
			data: { ...ALL_ROUTES, ...changes }
		});
		expect(res.ok(), await res.text()).toBe(true);
	}

	/** 画面を通さずにグループの書込みの許可を変える。 */
	async function permit(writable: boolean): Promise<void> {
		const path = `/api/collection-groups/${openId}/write-permission`;
		const shown = (await (await page.request.get(path, { headers })).json()) as {
			confirmation: string;
		};
		const res = await page.request.put(path, {
			headers: { ...headers, 'X-Banto-Expected-Write-Permission': shown.confirmation },
			data: { writable }
		});
		expect(res.ok(), await res.text()).toBe(true);
	}

	async function openContinuous(group: string, start: string): Promise<Locator> {
		await page.goto('/tags');
		await page
			.getByRole('treeitem')
			.filter({ hasText: group })
			.filter({ hasNotText: CONN })
			.first()
			.click();
		await page.getByRole('button', { name: '連続登録' }).click();
		const pane = page.getByRole('complementary', { name: '連続登録' });
		await pane.getByLabel('開始アドレス').fill(start);
		await pane.getByLabel('名前パターン').fill(`p${start}_{n}`);
		await pane.getByLabel('開始番号').fill('1');
		await pane.getByLabel('点数').fill('7');
		await expect(pane.getByRole('heading', { name: 'プレビュー（7件）' })).toBeVisible();
		return pane;
	}

	async function openCsvUpdate(rows: { name: string; address: string }[]): Promise<Locator> {
		await page.goto('/tags');
		await page.getByRole('button', { name: 'CSVインポート' }).click();
		const drawer = page.getByRole('dialog', { name: 'CSVインポート' });
		await drawer.getByTestId('tag-csv-mode-update').click();
		const csv = [
			'connection,group,name,address,dataType,stringLength,stringEncoding,unit,decimals,rawLo,rawHi,engLo,engHi,enabled,tagKind,expression,retain',
			...rows.map((r) => `${CONN},${OPEN},${r.name},${r.address},u16,,,,0,,,,,true,plc,,false`)
		].join('\n');
		await drawer
			.locator('input[type="file"]')
			.setInputFiles({ name: 'u.csv', mimeType: 'text/csv', buffer: Buffer.from(csv) });
		await expect(drawer.getByTestId('tag-csv-update-summary')).toContainText(
			`変更 ${rows.length} `
		);
		return drawer;
	}

	const button = (scope: Locator, name: string) => scope.getByRole('button', { name, exact: true });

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
		// 書けない番地（入力レジスタ）のタグ。CSV の更新で書ける番地へ移す。
		for (const [name, address] of [
			['csv_a', '30001'],
			['csv_b', '30002']
		]) {
			await create('/api/tags', {
				name,
				collectionGroupId: openId,
				address,
				dataType: 'u16',
				decimals: 0,
				enabled: true,
				tagKind: 'plc'
			});
		}
	});

	test.afterAll(async () => {
		await cleanupFixtures(page.request, headers, FIXTURES);
		await page.close();
	});

	test('連続登録: 名前と経路を見せてから登録できる', async () => {
		const pane = await openContinuous(OPEN, '40001');
		await expect(notice(pane)).toHaveCount(0);
		await button(pane, '検証').click();
		await expect(notice(pane)).toContainText('ほかのアプリから書けるようになるタグ（7 件）');
		await expect(notice(pane)).toContainText(`${CONN}.${OPEN}`);
		await expect(notice(pane)).toContainText('p40001_1、');
		await expect(notice(pane)).toContainText('ほか 2 件');
		await expect(notice(pane)).toContainText('REST・gRPC・MCP');
		await expect(notice(pane)).not.toContainText('p40001_7');
		await button(notice(pane), 'すべて表示').click();
		await expect(notice(pane)).toContainText('p40001_7');

		// 入力を変えると、古い確認は消える。
		await pane.getByLabel('点数').fill('6');
		await expect(notice(pane)).toHaveCount(0);
		await expect(button(pane, '登録')).toBeDisabled();
		await button(pane, '検証').click();
		await expect(notice(pane)).toContainText('（6 件）');
		await button(pane, '登録').click();
		await expect(page.getByText('6件登録しました')).toBeVisible();
		expect((await tagsOf(openId)).filter((t) => t.name.startsWith('p40001_'))).toHaveLength(6);
	});

	test('連続登録: 検証の後に公開が変わると断られ、検証し直すと登録できる', async () => {
		const pane = await openContinuous(OPEN, '40101');
		await button(pane, '検証').click();
		await expect(notice(pane)).toContainText('REST・gRPC・MCP');
		await publish({ rest: false, grpc: false, mcp: false });

		let saves = 0;
		page.on('request', (req) => {
			if (new URL(req.url()).pathname !== '/api/tags/batch') return;
			if ((req.postDataJSON() as { dryRun: boolean }).dryRun === false) saves += 1;
		});
		await button(pane, '登録').click();
		await expect(page.getByText(REFUSED)).toBeVisible();
		await expect(notice(pane)).toHaveCount(0);
		await expect(button(pane, '検証')).toBeEnabled();
		await expect(button(pane, '登録')).toBeDisabled();
		await expect(pane.getByLabel('開始アドレス')).toHaveValue('40101');
		await expect(pane.getByLabel('点数')).toHaveValue('7');
		expect(saves).toBe(1);
		expect((await tagsOf(openId)).filter((t) => t.name.startsWith('p40101_'))).toHaveLength(0);

		await button(pane, '検証').click();
		await expect(notice(pane)).toContainText('今はどのアプリからも書けません');
		await button(pane, '登録').click();
		await expect(page.getByText('7件登録しました')).toBeVisible();
		expect((await tagsOf(openId)).filter((t) => t.name.startsWith('p40101_'))).toHaveLength(7);
		await publish({});
	});

	test('連続登録: 書けないグループへの登録では何も出さない', async () => {
		const pane = await openContinuous(CLOSED, '40201');
		await button(pane, '検証').click();
		await expect(button(pane, '登録')).toBeEnabled();
		await expect(notice(pane)).toHaveCount(0);
		await button(pane, '登録').click();
		await expect(page.getByText('7件登録しました')).toBeVisible();
		expect(await tagsOf(closedId)).toHaveLength(7);
	});

	test('CSV の更新: 検証の後に許可が変わると断られ、検証し直すと更新できる', async () => {
		const drawer = await openCsvUpdate([
			{ name: 'csv_a', address: '40301' },
			{ name: 'csv_b', address: '40302' }
		]);
		const apply = drawer.getByTestId('tag-csv-update-apply');
		await drawer.getByTestId('tag-csv-update-validate').click();
		await expect(notice(drawer)).toContainText('（2 件）');
		await expect(notice(drawer)).toContainText('csv_a、csv_b');
		await expect(notice(drawer)).toContainText('REST・gRPC・MCP');
		await permit(false);

		await apply.click();
		await expect(page.getByText(REFUSED)).toBeVisible();
		await expect(notice(drawer)).toHaveCount(0);
		await expect(drawer.getByTestId('tag-csv-update-summary')).toContainText('変更 2 ');
		await expect(drawer.getByTestId('tag-csv-update-validate')).toBeEnabled();
		await expect(apply).toBeDisabled();
		const addresses = async () =>
			(await tagsOf(openId)).filter((t) => t.name.startsWith('csv_')).map((t) => t.address);
		expect(await addresses()).toEqual(['300001', '300002']);

		// 許可の無い今の設定では、書けるようになるタグは無い。
		await drawer.getByTestId('tag-csv-update-validate').click();
		await expect(apply).toBeEnabled();
		await expect(notice(drawer)).toHaveCount(0);
		await permit(true);
		await apply.click();
		await expect(page.getByText(REFUSED).last()).toBeVisible();
		await expect(apply).toBeDisabled();
		await drawer.getByTestId('tag-csv-update-validate').click();
		await expect(notice(drawer)).toContainText('csv_a、csv_b');
		await apply.click();
		await expect(page.getByText('2件更新しました')).toBeVisible();
		expect(await addresses()).toEqual(['400301', '400302']);
	});
});
