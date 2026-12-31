/**
 * 構成パッケージの取り込み: 接続・グループ・タグをまとめて検査し、新しくほかのアプリから書けるように
 * なるタグと誤りを見せてから、見せた内容のとおりに保存する（docs/simple-tag-setup-design.md §4.5、
 * docs/hub/hub-access-simplification-design.md §5.9）。
 * 前提データは REST で作る（`simulation: true`、実 PLC・実 PostgreSQL 不要）。
 */
import { Buffer } from 'node:buffer';
import { readFile } from 'node:fs/promises';
import { expect, test, type Page, type Request, type Route } from '@playwright/test';
import { CSRF_HEADERS, fetchAuthToken, injectAuthToken } from './banto-hub-auth';
import { cleanupFixtures } from './banto-hub-fixture-cleanup';

const CONN = 'e2e-pkgimp-conn';
const PG = 'e2e-pkgimp-pg';
const NEW_CONN = 'e2e-pkgimp-new';
const GROUP = 'e2e-pkgimp-group';
const NEW_GROUPS = ['e2e-pkgimp-fast', 'e2e-pkgimp-slow'];
const SINK = 'e2e-pkgimp-sink';
const FIXTURES = {
	groupNames: [GROUP, ...NEW_GROUPS],
	connectionNames: [CONN, PG, NEW_CONN]
};
const REGISTRY = '/api/config-package/registry';
const ALL_ROUTES = { rest: true, grpc: true, mcp: true, mqtt: true, opcua: true };
const REST_ONLY = { ...ALL_ROUTES, grpc: false, mcp: false };
const NOT_SAVED = '続き（DB 定義・sink group・MQTT・gRPC）は保存していません';

interface Named {
	id: number;
	name: string;
}
interface Package {
	plcConnections: ({ name: string } & Record<string, unknown>)[];
	collectionGroups: ({ name: string; plcConnectionName: string } & Record<string, unknown>)[];
	tags: ({ name: string; plcConnectionName: string; collectionGroupName: string } & Record<
		string,
		unknown
	>)[];
	sinkGroups: Record<string, unknown>[];
	dbResources?: unknown;
}

test.describe.serial('banto-hub 構成パッケージの取り込み', () => {
	let page: Page;
	let headers: Record<string, string>;
	let groupId: number;
	/** 画面から書き出したパッケージ（この spec の接続だけにしたもの）。 */
	let exported: Package;

	const notice = () => page.getByRole('region', { name: 'ほかのアプリから書けるようになるタグ' });
	const errors = () => page.getByRole('region', { name: '取り込めない項目' });
	const importButton = () => page.getByRole('button', { name: 'インポートを実行' });
	const done = () => page.getByText('インポート完了');
	const failure = () => page.locator('#config-package').getByRole('alert');
	const mqttPassword = () => page.getByLabel('MQTT パスワード');

	async function get<T>(path: string): Promise<T> {
		const res = await page.request.get(path, { headers });
		expect(res.ok(), await res.text()).toBe(true);
		return (await res.json()) as T;
	}

	async function create(path: string, data: object): Promise<number> {
		const res = await page.request.post(path, { headers, data });
		expect(res.ok(), await res.text()).toBe(true);
		return ((await res.json()) as Named).id;
	}

	/** 画面を通さずにグループの公開を変える。 */
	async function publish(settings: typeof ALL_ROUTES): Promise<void> {
		const res = await page.request.put(`/api/collection-groups/${groupId}/publication`, {
			headers,
			data: settings
		});
		expect(res.ok(), await res.text()).toBe(true);
	}

	const tagNames = async () => (await get<Named[]>('/api/tags')).map((t) => t.name);

	async function deleteSinks(): Promise<void> {
		for (const sink of await get<Named[]>('/api/sink/groups')) {
			if (sink.name === SINK) await page.request.delete(`/api/sink/groups/${sink.id}`, { headers });
		}
	}

	const newTag = (name: string, address: string, group = GROUP, connection = CONN) => ({
		...exported.tags[0],
		name,
		address,
		collectionGroupName: group,
		plcConnectionName: connection
	});

	const sinkOf = (name: string) => ({
		name: SINK,
		dbConnectionName: PG,
		mode: 'interval',
		intervalMs: 1000,
		tableName: 'public.e2e_pkgimp',
		storeBad: false,
		enabled: true,
		tags: [{ plcConnectionName: CONN, collectionGroupName: GROUP, tagName: name }]
	});

	/** 画面を開き直して、パッケージのファイルを選ぶ。 */
	async function choose(pkg: Package, reopen = true): Promise<void> {
		if (reopen) await page.goto('/settings/data');
		await page.locator('input[type="file"]').setInputFiles({
			name: 'package.json',
			mimeType: 'application/json',
			buffer: Buffer.from(JSON.stringify(pkg))
		});
	}

	const isDryRun = (request: Request) =>
		(request.postDataJSON() as { dryRun?: boolean } | null)?.dryRun === true;
	const isRegistry = (url: URL) => url.pathname === REGISTRY;

	/** 保存（dry run でないもの）の要求のパスを記録する。`stop` で終える。 */
	function recordSaves() {
		const paths: string[] = [];
		const listener = (request: Request) => {
			if (request.method() === 'GET') return;
			const { pathname } = new URL(request.url());
			if (pathname !== REGISTRY || !isDryRun(request)) paths.push(pathname);
		};
		page.on('request', listener);
		return { paths, stop: () => page.off('request', listener) };
	}

	/** 保存の応答だけを差し替える。 */
	const replaceSave = (reply: (route: Route) => Promise<void>) =>
		page.route(isRegistry, (route) =>
			isDryRun(route.request()) ? route.continue() : reply(route)
		);

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage();
		await page.goto('/login');
		const token = await fetchAuthToken(page.request);
		await injectAuthToken(page, token);
		headers = { ...CSRF_HEADERS, Authorization: `Bearer ${token}` };
		await deleteSinks();
		await cleanupFixtures(page.request, headers, FIXTURES);
		const connId = await create('/api/plc-connections', {
			name: CONN,
			protocol: 'modbus-tcp',
			enabled: true,
			simulation: true,
			settings: { host: '127.0.0.1', port: 502, unit_id: 1 }
		});
		await create('/api/plc-connections', {
			name: PG,
			protocol: 'postgres',
			enabled: false,
			simulation: false,
			settings: { host: '127.0.0.1', port: 5432, database: 'd', username: 'u', password: 'p' }
		});
		groupId = await create('/api/collection-groups', {
			name: GROUP,
			plcConnectionId: connId,
			periodMs: 1000,
			enabled: true
		});
		await create('/api/tags', {
			name: 'pkgimp_old',
			collectionGroupId: groupId,
			address: '40001',
			dataType: 'u16',
			decimals: 0,
			enabled: true,
			tagKind: 'plc'
		});
		await publish(REST_ONLY);

		await page.goto('/settings/data');
		const [download] = await Promise.all([
			page.waitForEvent('download'),
			page.getByRole('button', { name: 'JSON をダウンロード' }).click()
		]);
		const all = JSON.parse(await readFile(await download.path(), 'utf8')) as Package;
		exported = {
			...all,
			plcConnections: all.plcConnections.filter((c) => [CONN, PG].includes(c.name)),
			collectionGroups: all.collectionGroups.filter((g) => g.plcConnectionName === CONN),
			tags: all.tags.filter((t) => t.plcConnectionName === CONN),
			sinkGroups: [],
			dbResources: undefined
		};
		expect(exported.tags.map((t) => t.name)).toEqual(['pkgimp_old']);
	});

	test.afterEach(async () => {
		await page.unrouteAll({ behavior: 'ignoreErrors' });
	});

	test.afterAll(async () => {
		await deleteSinks();
		await cleanupFixtures(page.request, headers, FIXTURES);
		await page.close();
	});

	test('1. 誤りのあるパッケージは、一覧に出して実行させない。何も変わらない', async () => {
		const before = await get(REGISTRY);
		await choose({
			...exported,
			collectionGroups: [
				...exported.collectionGroups,
				{ ...exported.collectionGroups[0], name: NEW_GROUPS[0], periodMs: 123 }
			],
			tags: [...exported.tags, newTag('pkgimp_ok', '40010'), newTag('pkgimp_bad', 'zzz')]
		});
		await expect(errors()).toContainText('取り込めない項目（2 件）');
		await expect(errors()).toContainText(`グループ「${CONN}.${NEW_GROUPS[0]}」`);
		await expect(errors()).toContainText(`タグ「${CONN}.${GROUP}.pkgimp_bad」`);
		await expect(errors()).not.toContainText('pkgimp_ok');
		await expect(errors()).not.toContainText('periodMs');
		await expect(notice()).toHaveCount(0);
		await expect(importButton()).toBeDisabled();
		expect(await get(REGISTRY)).toEqual(before);
	});

	test('2. 確認の後に公開の経路が増えたら保存せず、新しい一覧を見せてから保存する', async () => {
		await choose({ ...exported, tags: [...exported.tags, newTag('pkgimp_conflict', '40002')] });
		await expect(notice()).toContainText('pkgimp_conflict');
		await expect(notice()).toContainText('経路: REST');
		await expect(notice()).not.toContainText('MCP');
		await mqttPassword().fill('keep-me');
		await publish(ALL_ROUTES);

		await importButton().click();
		await expect(failure()).toContainText('確認の後に設定が変わった');
		await expect(notice()).toContainText('MCP');
		await expect(mqttPassword()).toHaveValue('keep-me');
		await expect(done()).toHaveCount(0);
		expect(await tagNames()).not.toContain('pkgimp_conflict');

		await importButton().click();
		await expect(done()).toBeVisible();
		await expect(failure()).toHaveCount(0);
		expect(await tagNames()).toContain('pkgimp_conflict');
	});

	test('3. 反映に失敗したら、続きを保存せずに確認をやり直す', async () => {
		await replaceSave((route) =>
			route.fulfill({
				status: 500,
				json: { error: 'live_reconfigure_failed', message: '変更は保存しましたが、反映に失敗' }
			})
		);
		await choose({ ...exported, sinkGroups: [sinkOf('pkgimp_old')] });
		const saves = recordSaves();
		const rechecked = page.waitForRequest(
			(r) => r.method() === 'POST' && isRegistry(new URL(r.url())) && isDryRun(r)
		);
		await importButton().click();
		await expect(failure()).toContainText('変更は保存しましたが、反映に失敗');
		await expect(failure()).toContainText(NOT_SAVED);
		await rechecked;
		await expect(importButton()).toBeEnabled();
		saves.stop();
		expect(saves.paths).toEqual([REGISTRY]);
	});

	test('4. 通信が切れたら、保存されたか分からないと伝える。確認もできなければ実行させない', async () => {
		await choose({
			...exported,
			tags: [...exported.tags, newTag('pkgimp_cut', '40003')],
			sinkGroups: [sinkOf('pkgimp_old')]
		});
		await expect(notice()).toContainText('pkgimp_cut');
		await mqttPassword().fill('keep-me');
		await page.route(isRegistry, (route) => route.abort('connectionreset'));
		const saves = recordSaves();
		await importButton().click();
		await expect(failure()).toContainText('保存できたかどうか分かりません');
		await expect(failure()).toContainText(NOT_SAVED);
		await expect(page.getByText('今の設定で確認できませんでした')).toBeVisible();
		await expect(notice()).toHaveCount(0);
		await expect(importButton()).toHaveCount(0);

		await page.unrouteAll();
		await page.getByRole('button', { name: 'もう一度確認する' }).click();
		await expect(notice()).toContainText('pkgimp_cut');
		await expect(importButton()).toBeEnabled();
		await expect(mqttPassword()).toHaveValue('keep-me');
		saves.stop();
		expect(saves.paths).toEqual([REGISTRY]);
		expect(await tagNames()).not.toContain('pkgimp_cut');
	});

	test('5. sink の保存に失敗したら、取り込み済みのものと止まった所を伝える', async () => {
		await page.route('**/api/sink/groups', (route) =>
			route.request().method() === 'POST'
				? route.fulfill({ status: 500, json: { kind: 'other', message: '書けません' } })
				: route.continue()
		);
		await choose({
			...exported,
			tags: [...exported.tags, newTag('pkgimp_sink', '40004')],
			sinkGroups: [sinkOf('pkgimp_sink')]
		});
		const saves = recordSaves();
		await importButton().click();
		await expect(failure()).toContainText('接続・グループ・タグは取り込みましたが');
		await expect(failure()).toContainText(`sink group「${SINK}」`);
		await expect(failure()).toContainText('書けません');
		// 確認はやり直してあり、もう書けるようになっているタグは出ない。
		await expect(importButton()).toBeEnabled();
		await expect(notice()).toHaveCount(0);
		saves.stop();
		expect(saves.paths).toEqual([REGISTRY, '/api/sink/groups']);
		expect(await tagNames()).toContain('pkgimp_sink');
	});

	test('6. 続けて別のファイルを選ぶと、遅れて届いた前の確認では上書きされない', async () => {
		const withTag = (name: string) => ({
			...exported,
			tags: [...exported.tags, newTag(name, '40005')]
		});
		let release = () => {};
		const released = new Promise<void>((resolve) => (release = resolve));
		let arrive = () => {};
		const arrived = new Promise<void>((resolve) => (arrive = resolve));
		await page.route(
			isRegistry,
			async (route) => {
				arrive();
				await released;
				await route.continue();
			},
			{ times: 1 }
		);
		await choose(withTag('pkgimp_first'));
		await arrived;
		await choose(withTag('pkgimp_second'), false);
		await expect(notice()).toContainText('pkgimp_second');
		const late = page.waitForResponse((r) => isRegistry(new URL(r.url())));
		release();
		await (await late).finished();
		await page.evaluate(() => new Promise((resolve) => setTimeout(resolve, 200)));
		await expect(notice()).toContainText('pkgimp_second');
		await expect(notice()).not.toContainText('pkgimp_first');
		await importButton().click();
		await expect(done()).toBeVisible();
		const names = await tagNames();
		expect(names).toContain('pkgimp_second');
		expect(names).not.toContain('pkgimp_first');
	});

	test('7. 新しい接続・グループ・タグを、書けるようになるタグと経路を見せてから取り込む', async () => {
		const connection = exported.plcConnections.find((c) => c.name === CONN)!;
		const group = { ...exported.collectionGroups[0], plcConnectionName: NEW_CONN };
		await choose({
			...exported,
			plcConnections: [...exported.plcConnections, { ...connection, name: NEW_CONN }],
			collectionGroups: [
				...exported.collectionGroups,
				...NEW_GROUPS.map((name) => ({ ...group, name }))
			],
			tags: [
				...exported.tags,
				...NEW_GROUPS.map((name) => newTag('pkgimp_same', '40001', name, NEW_CONN))
			],
			sinkGroups: [
				{
					...sinkOf(''),
					tags: [
						{
							plcConnectionName: NEW_CONN,
							collectionGroupName: NEW_GROUPS[1],
							tagName: 'pkgimp_same'
						}
					]
				}
			]
		});
		await expect(notice()).toContainText('書けるようになるタグ（2 件）');
		for (const name of NEW_GROUPS) await expect(notice()).toContainText(`${NEW_CONN}.${name}`);
		await expect(notice()).toContainText('書込みに使える公開中の経路');
		await importButton().click();
		await expect(done()).toBeVisible();
		await expect(notice()).toHaveCount(0);
		await expect(importButton()).toHaveCount(0);

		const connections = await get<Named[]>('/api/plc-connections');
		const newConn = connections.find((c) => c.name === NEW_CONN)!;
		const groups = (
			await get<(Named & { plcConnectionId: number })[]>('/api/collection-groups')
		).filter((g) => g.plcConnectionId === newConn.id);
		expect(groups.map((g) => g.name).sort()).toEqual(NEW_GROUPS);
		const slow = groups.find((g) => g.name === NEW_GROUPS[1])!;
		const tag = (await get<(Named & { collectionGroupId: number })[]>('/api/tags')).find(
			(t) => t.name === 'pkgimp_same' && t.collectionGroupId === slow.id
		)!;
		const sinks =
			await get<(Named & { dbConnectionId: number; tagIds: number[] })[]>('/api/sink/groups');
		expect(sinks.find((s) => s.name === SINK)).toMatchObject({
			dbConnectionId: connections.find((c) => c.name === PG)!.id,
			tagIds: [tag.id]
		});
	});
});
