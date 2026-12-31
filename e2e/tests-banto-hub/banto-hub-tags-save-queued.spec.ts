/**
 * ロックダウン済み・収集中の Hub でのタグの保存（docs/simple-tag-setup-design.md §4.5）。
 * 書けない生存信号が生まれる変更は、反映待ちに積まずに画面で断る。書けるタグが増える変更は、
 * 確認の後に確認の値を持って積まれ、適用の時に食い違えば作り直しを案内する。
 * サーバーは `chromium-locked-down`（`banto-hub-status-pending-apply-cancel.spec.ts` と同じ）。
 */
import { expect, test, type Page } from '@playwright/test';
import { CSRF_HEADERS, fetchAuthToken, injectAuthToken } from './banto-hub-auth';
import { cleanupFixtures } from './banto-hub-fixture-cleanup';

const CONN = 'e2e-savequeue-conn';
const OPEN = 'e2e-savequeue-open';
const CLOSED = 'e2e-savequeue-closed';
const BEAT = 'sq_beat';
const MOVE = 'sq_move';
const FIXTURES = { groupNames: [OPEN, CLOSED], connectionNames: [CONN] };
const HINT = '反映待ちの変更が関わる場合は、先に適用してください。';
const REASON = `生存信号のタグ（${CONN}.${OPEN}.${BEAT}）に書き込めなくなる`;

interface Pending {
	id: number;
	state: string;
	source: string;
	payload: { expectedWritePermission?: string };
}

test.describe.serial('banto-hub タグの保存: ロックダウン済み・収集中', () => {
	let page: Page;
	let headers: Record<string, string>;
	let openId: number;
	let closedId: number;

	const dialog = () =>
		page.getByRole('alertdialog', { name: 'ほかのアプリから書けるようになります' });

	async function post(path: string, data?: object, status = 200): Promise<{ id: number }> {
		const res = await page.request.post(path, { headers, data });
		expect(res.status(), await res.text()).toBe(status);
		return (await res.json()) as { id: number };
	}

	const tagBody = (name: string, address: string, collectionGroupId: number, more = {}) => ({
		name,
		collectionGroupId,
		address,
		dataType: 'u16',
		decimals: 0,
		enabled: true,
		tagKind: 'plc',
		...more
	});

	async function pending(): Promise<Pending[]> {
		const res = await page.request.get('/api/pending-changes', { headers });
		return ((await res.json()) as Pending[]).filter((c) => c.state === 'pending');
	}

	const tags = async () => (await page.request.get('/api/tags', { headers })).json();

	async function openEdit(name: string) {
		await page.goto('/tags');
		await page.getByPlaceholder('名前・アドレスで検索').fill(name);
		await page.getByRole('gridcell', { name, exact: true }).click();
		return page.getByRole('complementary', { name: `${name} を編集` });
	}

	async function cancelPending(): Promise<void> {
		for (const change of await pending()) await post(`/api/pending-changes/${change.id}/cancel`);
	}

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage();
		await page.goto('/login');
		const token = await fetchAuthToken(page.request);
		await injectAuthToken(page, token);
		headers = { ...CSRF_HEADERS, Authorization: `Bearer ${token}` };
		await cancelPending();
		await cleanupFixtures(page.request, headers, FIXTURES);
		const conn = await post('/api/plc-connections', {
			name: CONN,
			protocol: 'modbus-tcp',
			settings: { host: '127.0.0.1', port: 15022, unit_id: 1 }
		});
		const group = { plcConnectionId: conn.id, periodMs: 1000 };
		openId = (await post('/api/collection-groups', { ...group, name: OPEN })).id;
		closedId = (await post('/api/collection-groups', { ...group, name: CLOSED, writable: false }))
			.id;
		await post('/api/tags', tagBody(BEAT, '40001', openId, { writeKind: 'heartbeat' }));
		await post('/api/tags', tagBody(MOVE, '40002', closedId));
		await post('/api/local-admin/lock-down');
		await post('/api/collection/start-all-simulation');
	});

	test.afterAll(async () => {
		await cancelPending();
		await post('/api/collection/stop');
		await cleanupFixtures(page.request, headers, FIXTURES);
		await page.close();
	});

	test('1. 生存信号に書けなくなる編集は、タグ名を出して断り、積まない', async () => {
		const before = await tags();
		const pane = await openEdit(BEAT);
		await pane.getByLabel('アドレス').fill('30001');
		await pane.getByRole('button', { name: '保存', exact: true }).click();
		const alert = pane.getByRole('alert').filter({ hasText: REASON });
		await expect(alert).toBeVisible();
		await expect(alert).not.toContainText(HINT);
		await expect(pane.getByLabel('アドレス')).toHaveValue('30001');
		expect(await pending()).toHaveLength(0);
		expect(await tags()).toEqual(before);
	});

	test('2. 反映待ちがあれば「先に適用」の案内も出す。編集・一括の移動とも積まない', async () => {
		await post('/api/tags', tagBody('sq_other', '40009', closedId), 202);
		expect(await pending()).toHaveLength(1);
		const before = await tags();

		const pane = await openEdit(BEAT);
		await pane.getByLabel('収集グループ').selectOption(String(closedId));
		await pane.getByRole('button', { name: '保存', exact: true }).click();
		const alert = pane.getByRole('alert').filter({ hasText: '生存信号のタグ' });
		await expect(alert).toContainText(BEAT);
		await expect(alert).toContainText(HINT);
		await expect(pane.getByLabel('収集グループ')).toHaveValue(String(closedId));

		page.once('dialog', (d) => void d.accept());
		await page.goto('/tags');
		await page.getByPlaceholder('名前・アドレスで検索').fill(BEAT);
		await page.getByTestId('tag-selection-mode-toggle').click();
		await page.getByRole('gridcell', { name: BEAT, exact: true }).click();
		await page.getByTestId('tag-bulk-move-open').click();
		await page.getByTestId('tag-bulk-target-group').selectOption(String(closedId));
		await page.getByTestId('tag-bulk-apply').click();
		const toast = page.getByText('生存信号のタグ').filter({ hasText: BEAT });
		await expect(toast).toContainText(HINT);

		expect(await pending()).toHaveLength(1);
		expect(await tags()).toEqual(before);
		await cancelPending();
	});

	test('3. 名前の重複も版の食い違いも、積まずに画面に出す', async () => {
		const pane = await openEdit(MOVE);
		await pane.getByLabel('収集グループ').selectOption(String(openId));
		await pane.getByLabel('名前').fill(BEAT);
		await pane.getByRole('button', { name: '保存', exact: true }).click();
		await expect(pane.locator('#tag-name-err')).toContainText('既に使用されています');
		expect(await pending()).toHaveLength(0);

		// 開いた後に、ほかの変更が適用されて版が進む。
		await pane.getByLabel('名前').fill(MOVE);
		const { id } = ((await tags()) as { id: number; name: string }[]).find((t) => t.name === MOVE)!;
		const res = await page.request.put(`/api/tags/${id}`, {
			headers,
			data: tagBody(MOVE, '40002', closedId, { unit: 'kPa' })
		});
		expect(res.status()).toBe(202);
		await post(`/api/pending-changes/${(await pending())[0].id}/apply`);
		await pane.getByRole('button', { name: '保存', exact: true }).click();
		await expect(pane.getByText('他のクライアントが先に更新しています')).toBeVisible();
		await expect(pane.locator('tr', { hasText: '単位' })).toContainText('kPa');
		expect(await pending()).toHaveLength(0);
	});

	test('4. 書けるタグが増える編集は確認の後に積まれ、適用の時に食い違えば作り直しを案内する', async () => {
		const pane = await openEdit(MOVE);
		await pane.getByLabel('収集グループ').selectOption(String(openId));
		await pane.getByRole('button', { name: '保存', exact: true }).click();
		await expect(dialog()).toContainText(MOVE);
		await expect(dialog()).toContainText('REST・gRPC・MCP');
		expect(await pending()).toHaveLength(0);
		await dialog().getByRole('button', { name: '保存', exact: true }).click();
		await expect.poll(async () => (await pending()).length).toBe(1);
		const [change] = await pending();
		expect(change.source).toBe('tags.update');
		expect(change.payload.expectedWritePermission).toMatch(/^[0-9a-f]{64}$/);

		const published = await page.request.put(`/api/collection-groups/${openId}/publication`, {
			headers,
			data: { rest: false, grpc: true, mcp: true, mqtt: true, opcua: true }
		});
		expect(published.status(), await published.text()).toBe(200);
		const before = await tags();
		page.once('dialog', (d) => void d.accept());
		await page.goto('/status');
		const row = page.locator('tbody tr', { hasText: `#${change.id}` });
		await row.getByRole('button', { name: '適用' }).click();
		await expect(
			page.getByText('この提案を破棄し、最新の内容を確認してから再作成してください。').first()
		).toBeVisible();
		await expect(row).toContainText('失敗');
		expect(await tags()).toEqual(before);
	});
});
