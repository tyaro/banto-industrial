/**
 * #1324 段 4（2026-12-05）: OPC UA の接続で記録する一巡の実 DOM 固定。
 *
 * 相手は `playwright.config.ts` の 3 つ目の `webServer` が起動する **OPC UA の
 * 模擬サーバー**（`apps/chronogazer/core/examples/dev_plc.rs --protocol opcua`、
 * `banto-opcua-server`、127.0.0.1:8809、暗号化なし・匿名）。NodeId
 * `nsu=urn:banto:opcua:tags;s=PLC2.Cell1.Ramp`（Double）が 1 秒ごとに +1 される。
 * ChronoGazer から見ると**普通の `opcua` 接続**で、製品の `simulation` は使わない
 * （値が記録されないため。`user-simulator-roundtrip.spec.ts` の冒頭の doc と同じ）。
 *
 * ## 画面で操作するところ・REST を使うところ
 *
 * - **画面**: 接続（種類 OPC UA・`endpointUrl`）・収集グループ・記録項目（NodeId・
 *   Double）の作成（`/tags`）、平文・匿名の注意書きの表示、収集の開始・停止と接続状態
 *   （`/settings/collect`）。
 * - **REST**: 現在値（`GET /api/collect/values`。`user-simulator-roundtrip.spec.ts` の
 *   テスト 7 と同じく、値は REST で読む）、履歴（`GET /api/collect/history`。現在値だけ
 *   更新されて保存行が残らない回帰を捕まえる）、後始末、**string の記録項目の拒否**。画面の
 *   「データ型」には string の選択肢が無い（`TagDataType` に含まれない）ので、
 *   画面では選べないことを確かめ、拒否そのもの（422・`field_errors`・理由の文言）は
 *   `POST /api/tags` で確かめる。
 *
 * テスト 6（2026-12-06）は同じ接続を画面で `readMode = subscribe`（購読）に変えて
 * 保存し、収集を開始して、値が good で増え履歴にも入ることを確かめる（購読の一巡）。
 *
 * ## ファイル名（実行順）
 *
 * `workers: 1` でファイル名の辞書順に実行する。このスペックは収集を開始・停止する
 * ので、起動直後の「収集対象がありません」を前提にする `user-settings-collect.spec.ts`
 * より**後**でなければならない（`user-opcua-*` だと `o` < `s` で前に来てしまう）。
 * そこで `user-simulator-roundtrip.spec.ts` と同じ `user-simulator-*` にした。
 *
 * ## 後始末
 *
 * `user-simulator-roundtrip.spec.ts` と同じ流儀: `beforeAll`（前回の失敗の残り）と
 * `afterAll` の両方で、収集を止め、このスペックのタグ → グループ → 接続を名前で
 * 消す。他のスペックが残した有効な接続（実在しうる機器のアドレス）は `beforeAll` で
 * 一時的に無効にし、`afterAll` で戻す。
 */
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import {
	openCreateConnection,
	openCreateGroup,
	openCreateRecord,
	openSettingsTab,
	recordList,
	selectTreeNode,
	settingsPane,
	treeNode
} from './records-page';

const ADMIN_USERNAME = 'e2e-admin';
const ADMIN_PASSWORD = 'E2eAdminPass1';

/** playwright.config.ts の `DEV_PLC_OPCUA_PORT` と同じ値。 */
const OPCUA_PORT = 8809;
const ENDPOINT_URL = `opc.tcp://127.0.0.1:${OPCUA_PORT}/`;
/** dev_plc の OPC UA の NodeId（`opcua_node_id()`）。 */
const RAMP_NODE_ID = 'nsu=urn:banto:opcua:tags;s=PLC2.Cell1.Ramp';

const CONNECTION_NAME = 'E2E-OPCUA接続';
const GROUP_NAME = 'E2E-OPCUA一巡グループ';
const TAG_NAME = 'E2E-OPCUAランプ';
const STRING_TAG_NAME = 'E2E-OPCUA文字列';

/** `driverNotices.ts` の `OPCUA_PLAINTEXT_NOTICE` の一部。 */
const PLAINTEXT_NOTICE = '暗号化なし（SecurityPolicy None）・匿名でつなぎます';
/** `rest.rs` の `TAG_STRING_TYPE_REJECTED_MESSAGE` の一部。 */
const STRING_REJECTED_MESSAGE = '文字列の記録項目は登録できません';

const CSRF_HEADERS = { 'X-Banto-Client': 'banto' };
type ApiHeaders = Record<string, string>;

interface ConnectionRow {
	id: number;
	name: string;
	protocol: string;
	settings: Record<string, unknown>;
	enabled: boolean;
}
interface NamedRow {
	id: number;
	name: string;
}

async function login(page: Page): Promise<void> {
	await page.goto('/login');
	await page.getByLabel('ユーザー名').fill(ADMIN_USERNAME);
	await page.getByLabel('パスワード').fill(ADMIN_PASSWORD);
	await page.getByRole('button', { name: 'ログイン' }).click();
	await expect(page).toHaveURL(/\/monitor$/);
}

/** 画面のログインは Bearer をストレージに置くだけなので、REST は自分でログインする。 */
async function fetchApiHeaders(request: APIRequestContext): Promise<ApiHeaders> {
	const res = await request.post('/api/auth/login', {
		headers: CSRF_HEADERS,
		data: { username: ADMIN_USERNAME, password: ADMIN_PASSWORD }
	});
	const body = (await res.json()) as { success: boolean; token?: string; error?: string };
	if (!body.success || !body.token) {
		throw new Error(`REST のログインに失敗しました: ${body.error ?? res.status()}`);
	}
	return { ...CSRF_HEADERS, Authorization: `Bearer ${body.token}` };
}

async function getList<T>(
	request: APIRequestContext,
	headers: ApiHeaders,
	url: string
): Promise<T[]> {
	const res = await request.get(url, { headers });
	if (!res.ok()) throw new Error(`GET ${url} が ${res.status()}: ${await res.text()}`);
	return (await res.json()) as T[];
}

async function setConnectionEnabled(
	request: APIRequestContext,
	headers: ApiHeaders,
	conn: ConnectionRow,
	enabled: boolean
): Promise<void> {
	const res = await request.put(`/api/plc-connections/${conn.id}`, {
		headers,
		data: { name: conn.name, protocol: conn.protocol, enabled, settings: conn.settings }
	});
	if (!res.ok()) {
		throw new Error(
			`PUT /api/plc-connections/${conn.id}（enabled=${enabled}）が ${res.status()}: ${await res.text()}`
		);
	}
}

/** 1 手ずつ試し、失敗は集めて返す（1 つの失敗で残りを止めない）。 */
async function attempt(failures: string[], what: string, step: () => Promise<void>): Promise<void> {
	try {
		await step();
	} catch (err) {
		failures.push(`${what}: ${err instanceof Error ? err.message : String(err)}`);
	}
}

/** 収集を止め、このスペックのタグ → グループ → 接続を名前で消す（冪等）。 */
async function cleanupFixtures(request: APIRequestContext, headers: ApiHeaders): Promise<string[]> {
	const failures: string[] = [];
	await attempt(failures, '収集の停止', async () => {
		const res = await request.post('/api/collect/stop', { headers });
		if (!res.ok()) throw new Error(`${res.status()}: ${await res.text()}`);
	});
	const deleteByName = async (listUrl: string, names: string[]): Promise<void> => {
		const rows = await getList<NamedRow>(request, headers, listUrl);
		for (const row of rows.filter((r) => names.includes(r.name))) {
			const res = await request.delete(`${listUrl}/${row.id}`, { headers });
			if (res.status() !== 204 && res.status() !== 404) {
				throw new Error(`DELETE ${listUrl}/${row.id} が ${res.status()}: ${await res.text()}`);
			}
		}
	};
	await attempt(failures, 'タグの削除', () =>
		deleteByName('/api/tags', [TAG_NAME, STRING_TAG_NAME])
	);
	await attempt(failures, '収集グループの削除', () =>
		deleteByName('/api/collection-groups', [GROUP_NAME])
	);
	await attempt(failures, 'PLC接続の削除', () =>
		deleteByName('/api/plc-connections', [CONNECTION_NAME])
	);
	return failures;
}

/** `chronogazer_core::collect::CurrentSampleView` の読み出し。 */
type ValuesReadout =
	| { state: 'notRunning' }
	| { state: 'unavailable' }
	| {
			state: 'ready';
			data: Record<string, { value: number | null; quality: string } | undefined>;
	  };

/** 現在値を 1 回読む（読めなければ `null`）。 */
async function readValue(
	request: APIRequestContext,
	headers: ApiHeaders,
	tagId: number
): Promise<{ value: number | null; quality: string } | null> {
	const res = await request.get('/api/collect/values', { headers });
	if (!res.ok()) return null;
	const body = (await res.json()) as ValuesReadout;
	if (body.state !== 'ready') return null;
	return body.data[`tag:${tagId}`] ?? null;
}

type HistoryReadout =
	| { state: string }
	| {
			state: 'ready';
			data: {
				series: {
					tagId: number;
					points: { tMs: number; min: number | null; max: number | null }[];
				}[];
			};
	  };

/** 履歴の値の入った点（時刻の昇順）を読む（読めなければ空）。 */
async function readHistoryPoints(
	request: APIRequestContext,
	headers: ApiHeaders,
	tagId: number,
	fromMs: number
): Promise<{ min: number; max: number }[]> {
	const url = `/api/collect/history?tagIds=${tagId}&fromMs=${fromMs}&toMs=${Date.now()}&bins=100`;
	const res = await request.get(url, { headers });
	if (!res.ok()) return [];
	const body = (await res.json()) as HistoryReadout;
	if (body.state !== 'ready' || !('data' in body)) return [];
	const points = body.data.series.find((s) => s.tagId === tagId)?.points ?? [];
	return points.flatMap((p) =>
		p.min !== null && p.max !== null ? [{ min: p.min, max: p.max }] : []
	);
}

test.describe.serial('chronogazer OPC UA 模擬サーバー相手の収集の一巡（#1324 段 4）', () => {
	let page: Page;
	let apiHeaders: ApiHeaders;
	let disabledByUs: ConnectionRow[] = [];
	let groupId: number;
	let tagId: number;

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage();
		await login(page);
		apiHeaders = await fetchApiHeaders(page.request);

		const failures = await cleanupFixtures(page.request, apiHeaders);
		expect(failures, `前回分の後始末に失敗しました: ${failures.join(' / ')}`).toEqual([]);

		// 他のスペックが残した有効な接続（実在しうる機器へ接続しに行く）を外す。
		const connections = await getList<ConnectionRow>(
			page.request,
			apiHeaders,
			'/api/plc-connections'
		);
		for (const conn of connections.filter((c) => c.enabled && c.name !== CONNECTION_NAME)) {
			await setConnectionEnabled(page.request, apiHeaders, conn, false);
			disabledByUs.push(conn);
		}
	});

	test.afterAll(async () => {
		if (!apiHeaders) apiHeaders = await fetchApiHeaders(page.request);
		const failures = await cleanupFixtures(page.request, apiHeaders);
		for (const conn of disabledByUs) {
			await attempt(failures, `接続 ${conn.name} を有効に戻す`, () =>
				setConnectionEnabled(page.request, apiHeaders, conn, true)
			);
		}
		disabledByUs = [];
		await page.close();
		expect(failures, `後始末に失敗しました: ${failures.join(' / ')}`).toEqual([]);
	});

	test('1. OPC UA の接続を画面から作ると、平文・匿名の注意書きが出る', async () => {
		await page.goto('/tags');
		await expect(page.getByRole('heading', { level: 2, name: '記録' })).toBeVisible();

		const connForm = await openCreateConnection(page);
		await connForm.getByLabel('名前').fill(CONNECTION_NAME);
		await connForm.getByLabel('プロトコル').selectOption('opcua');
		// 注意書きはプロトコルを選んだ時点で出る（`driverNotices.ts`）。
		await expect(connForm.getByTestId('driver-notice')).toContainText(PLAINTEXT_NOTICE);
		await connForm.getByTestId('driver-field-endpointUrl').locator('input').fill(ENDPOINT_URL);
		await connForm.getByRole('button', { name: '作成' }).click();
		await expect(treeNode(page, CONNECTION_NAME)).toHaveAttribute('aria-selected', 'true');

		const created = (
			await getList<ConnectionRow>(page.request, apiHeaders, '/api/plc-connections')
		).find((c) => c.name === CONNECTION_NAME);
		expect(created, '作った接続が一覧に無い').toBeDefined();
		expect(created?.protocol).toBe('opcua');
		expect(created?.settings['endpointUrl']).toBe(ENDPOINT_URL);
	});

	test('2. 収集グループと、NodeId で指す数値（Double）の記録項目を画面から作る', async () => {
		const groupForm = await openCreateGroup(page);
		await groupForm.getByLabel('名前').fill(GROUP_NAME);
		await groupForm.getByLabel('接続').selectOption({ label: `${CONNECTION_NAME}（opcua）` });
		await groupForm.getByLabel('収集周期').selectOption({ label: '100ms' });
		await groupForm.getByRole('button', { name: '作成' }).click();
		await expect(treeNode(page, GROUP_NAME)).toHaveAttribute('aria-selected', 'true');

		const tagForm = await openCreateRecord(page);
		// 画面のデータ型には string の選択肢が無い（文字列は記録項目にしない）。
		await expect(tagForm.getByLabel('データ型').locator('option[value="string"]')).toHaveCount(0);
		await tagForm.getByLabel('名前').fill(TAG_NAME);
		await tagForm.getByLabel('収集グループ').selectOption({ label: GROUP_NAME });
		await tagForm.getByLabel('デバイスアドレス').fill(RAMP_NODE_ID);
		await tagForm.getByLabel('データ型').selectOption('f64');
		await tagForm.getByRole('button', { name: '作成' }).click();
		await expect(recordList(page).getByText(TAG_NAME)).toBeVisible();

		const group = (
			await getList<NamedRow>(page.request, apiHeaders, '/api/collection-groups')
		).find((g) => g.name === GROUP_NAME);
		const tag = (await getList<NamedRow>(page.request, apiHeaders, '/api/tags')).find(
			(t) => t.name === TAG_NAME
		);
		expect(group, '作った収集グループが無い').toBeDefined();
		expect(tag, '作った記録項目が無い').toBeDefined();
		groupId = group?.id ?? -1;
		tagId = tag?.id ?? -1;
	});

	test('3. 型に string を選んだ記録項目は理由つきで断られ、作られない', async () => {
		// 画面では選べないので REST（ログイン済みの Bearer）で送る。
		const res = await page.request.post('/api/tags', {
			headers: apiHeaders,
			data: {
				name: STRING_TAG_NAME,
				collectionGroupId: groupId,
				address: RAMP_NODE_ID,
				dataType: 'string',
				decimals: 0,
				enabled: true
			}
		});
		expect(res.status(), `POST /api/tags が ${res.status()}`).toBe(422);
		const body = (await res.json()) as { field_errors?: { field: string; message: string }[] };
		expect(body.field_errors?.[0]?.field).toBe('dataType');
		expect(body.field_errors?.[0]?.message).toContain(STRING_REJECTED_MESSAGE);

		const tags = await getList<NamedRow>(page.request, apiHeaders, '/api/tags');
		expect(tags.map((t) => t.name)).not.toContain(STRING_TAG_NAME);
	});

	test('4. 収集を開始すると OPC UA の接続が「接続中」になり、値が good で時間とともに変わる', async () => {
		await page.goto('/settings/collect');
		await expect(page.locator('p.status')).toHaveText(/^状態: (収集対象がありません|停止)$/);
		const startedAtMs = Date.now();
		await page.getByRole('button', { name: '収集を開始' }).click();
		await expect(page.locator('p.status')).toHaveText('状態: 収集中（グループ1件 / タグ1件）');
		const row = page
			.locator('table.collect-connections tbody tr')
			.filter({ hasText: CONNECTION_NAME });
		await expect(row).toContainText('接続中', { timeout: 20_000 });
		await expect(row).not.toContainText('再接続中');

		// 収集の遅れの表に、動いているグループの行が接続の名前と周期付きで出る。
		const timingRow = page.locator('table.collect-timing tbody tr');
		await expect(timingRow).toHaveCount(1);
		await expect(timingRow).toContainText(CONNECTION_NAME);
		await expect(timingRow).toContainText(/\d+ ms/);

		// 値は good で届き、模擬サーバーが 1 秒ごとに +1 するので、後の読み出しは
		// 最初に good で読めた値より大きくなる。
		let first: number | undefined;
		await expect(async () => {
			const sample = await readValue(page.request, apiHeaders, tagId);
			expect(sample?.quality).toBe('good');
			expect(sample?.value).not.toBeNull();
			first = sample?.value ?? undefined;
		}).toPass({ timeout: 20_000 });
		expect(first, '最初の値').toBeDefined();
		await expect(async () => {
			const sample = await readValue(page.request, apiHeaders, tagId);
			expect(sample?.quality).toBe('good');
			expect(sample?.value ?? Number.NaN).toBeGreaterThan(first ?? Number.POSITIVE_INFINITY);
		}).toPass({ timeout: 20_000 });

		// 現在値だけでなく履歴にも残る: 収集開始以降の値の入った点が 2 つ以上あり、増えている。
		await expect(async () => {
			const points = await readHistoryPoints(page.request, apiHeaders, tagId, startedAtMs);
			expect(points.length, '履歴の値の入った点の数').toBeGreaterThanOrEqual(2);
			expect(points[points.length - 1].max).toBeGreaterThan(points[0].min);
		}).toPass({ timeout: 20_000 });
	});

	test('5. 停止すると「停止」になる', async () => {
		await page.goto('/settings/collect');
		await expect(page.locator('p.status')).toHaveText(/^状態: 収集中/);
		await page.getByRole('button', { name: '収集を停止' }).click();
		await expect(page.locator('p.status')).toHaveText('状態: 停止');
	});

	test('6. 接続の読み方を「購読」に変えて保存し、開始すると値が good で増え、履歴にも入る', async () => {
		// 接続の編集（`/tags` の「設定」タブ）。`readMode` は選択肢（周期 Read / 購読）。
		await page.goto('/tags');
		await selectTreeNode(page, CONNECTION_NAME);
		await openSettingsTab(page);
		const detail = settingsPane(page);
		await expect(
			detail.getByRole('heading', { level: 3, name: `${CONNECTION_NAME} を編集` })
		).toBeVisible();
		await detail.getByTestId('driver-field-readMode').locator('select').selectOption('subscribe');
		const putDone = page.waitForResponse(
			(res) => res.request().method() === 'PUT' && /\/api\/plc-connections\/\d+$/.test(res.url())
		);
		await detail.getByRole('button', { name: '保存' }).click();
		expect((await putDone).ok()).toBe(true);
		const saved = (
			await getList<ConnectionRow>(page.request, apiHeaders, '/api/plc-connections')
		).find((c) => c.name === CONNECTION_NAME);
		expect(saved?.settings['readMode']).toBe('subscribe');

		await page.goto('/settings/collect');
		await expect(page.locator('p.status')).toHaveText(/^状態: 停止$/);
		const startedAtMs = Date.now();
		await page.getByRole('button', { name: '収集を開始' }).click();
		await expect(page.locator('p.status')).toHaveText('状態: 収集中（グループ1件 / タグ1件）');
		const row = page
			.locator('table.collect-connections tbody tr')
			.filter({ hasText: CONNECTION_NAME });
		await expect(row).toContainText('接続中', { timeout: 20_000 });

		// 購読でも模擬サーバーの 1 秒ごとの +1 が good で届く。
		let first: number | undefined;
		await expect(async () => {
			const sample = await readValue(page.request, apiHeaders, tagId);
			expect(sample?.quality).toBe('good');
			expect(sample?.value).not.toBeNull();
			first = sample?.value ?? undefined;
		}).toPass({ timeout: 20_000 });
		expect(first, '最初の値').toBeDefined();
		await expect(async () => {
			const sample = await readValue(page.request, apiHeaders, tagId);
			expect(sample?.quality).toBe('good');
			expect(sample?.value ?? Number.NaN).toBeGreaterThan(first ?? Number.POSITIVE_INFINITY);
		}).toPass({ timeout: 20_000 });
		await expect(async () => {
			const points = await readHistoryPoints(page.request, apiHeaders, tagId, startedAtMs);
			expect(points.length, '履歴の値の入った点の数').toBeGreaterThanOrEqual(2);
			expect(points[points.length - 1].max).toBeGreaterThan(points[0].min);
		}).toPass({ timeout: 20_000 });

		await page.getByRole('button', { name: '収集を停止' }).click();
		await expect(page.locator('p.status')).toHaveText('状態: 停止');
	});
});
