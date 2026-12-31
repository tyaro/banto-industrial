/**
 * 「読み取り専用」の表示・書けない理由・「以前の設定で読み取り専用」の印を外す操作
 * （docs/simple-tag-setup-design.md §4.2・§4.4）。
 * 印は前の版から更新した DB にだけ残り、今の Hub には付ける口が無いので、E2E 用の DB に直接書く。
 * 接続はどれもシミュレーション（収集は動かさない。実 PLC 不要）。
 */
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { expect, test, type Page } from '@playwright/test';
import { CSRF_HEADERS, fetchAuthToken, injectAuthToken } from './banto-hub-auth';
import { cleanupFixtures } from './banto-hub-fixture-cleanup';

const CONN = 'e2e-read-only-conn';
const GROUP = 'e2e-read-only-a';
const OTHER_GROUP = 'e2e-read-only-b';
const MODBUS_CONN = 'e2e-read-only-modbus';
const MODBUS_GROUP = 'e2e-read-only-c';
const MARKED = ['e2e-ro-1', 'e2e-ro-2', 'e2e-ro-3', 'e2e-ro-4'];
const OTHER_MARKED = 'e2e-ro-other';
const OPEN = 'e2e-ro-open';
const INPUT = 'e2e-ro-input';
const VIEWER_PREFIX = 'e2e-ro-viewer-';
const PERMISSION = 'ほかのアプリからの書込みを許可（読み書き可）';
const MARK = '以前の設定で読み取り専用';

interface Named {
	id: number;
	name: string;
}

test.describe.serial('banto-hub タグ登録: 読み取り専用の表示と印を外す操作', () => {
	let page: Page;
	let headers: Record<string, string>;
	let groupId: number;
	let otherGroupId: number;
	let modbusGroupId: number;
	let connId: number;
	let clears = 0;

	const permissionPath = (id: number) => `/api/collection-groups/${id}/write-permission`;
	const panel = () => page.getByRole('region', { name: PERMISSION });
	const toggle = () => panel().getByRole('switch', { name: PERMISSION });
	const section = () => panel().getByRole('group', { name: MARK });
	const clearButton = () => section().getByRole('button', { name: 'グループの設定に合わせる' });
	const dialog = () => page.getByRole('alertdialog');
	const count = () => page.getByTestId('tag-read-only-marks');
	const badge = () => page.getByTestId('tag-group-read-only');
	const treeRow = () => page.getByRole('treeitem', { name: new RegExp(`^${GROUP} `) });
	const writableCell = (name: string) =>
		page
			.getByRole('row')
			.filter({ has: page.getByRole('gridcell', { name, exact: true }) })
			.getByRole('gridcell')
			.last();

	async function listNames(path: string): Promise<Named[]> {
		return (await (await page.request.get(path, { headers })).json()) as Named[];
	}

	async function send(method: 'post' | 'put', path: string, data: unknown): Promise<unknown> {
		const res = await page.request[method](path, { headers, data });
		expect(res.ok(), await res.text()).toBe(true);
		return res.json();
	}

	/** 画面を通さずに、確認の値を付けて許可を変える・印を外す。 */
	async function changeElsewhere(id: number, change: { writable: boolean } | { tagIds: number[] }) {
		const path = permissionPath(id);
		const shown = (await (await page.request.get(path, { headers })).json()) as {
			confirmation: string;
		};
		const options = {
			headers: { ...headers, 'X-Banto-Expected-Write-Permission': shown.confirmation },
			data: change
		};
		const res =
			'writable' in change
				? await page.request.put(path, options)
				: await page.request.post(`${path}/clear-read-only`, options);
		expect(res.ok(), await res.text()).toBe(true);
	}

	/** Hub の DB のタグに印を付ける。稼働中の内容には、次に設定を変えたときに入る。 */
	function markReadOnly(names: string[]): void {
		const db = new DatabaseSync(
			path.join(process.env.BANTO_HUB_E2E_DB_DIR!, 'banto-hub-e2e.sqlite3'),
			{ timeout: 5000 }
		);
		try {
			const update = db.prepare('UPDATE tags SET writable = 0 WHERE name = ?');
			for (const name of names) expect(update.run(name).changes).toBe(1);
		} finally {
			db.close();
		}
	}

	async function open(target: string, tab: 'list' | 'settings' = 'list'): Promise<void> {
		await page.goto(`/tags?target=${target}${tab === 'settings' ? '&tab=settings' : ''}`);
		if (tab === 'settings') await expect(toggle()).toBeEnabled();
	}

	async function pick(...names: string[]): Promise<void> {
		for (const name of names) await section().getByRole('checkbox', { name, exact: true }).check();
	}

	async function deleteViewers(): Promise<void> {
		for (const user of (await (await page.request.get('/api/users', { headers })).json()) as Array<{
			id: number;
			username: string;
		}>) {
			if (user.username.startsWith(VIEWER_PREFIX)) {
				await page.request.delete(`/api/users/${user.id}`, { headers });
			}
		}
	}

	const cleanup = () =>
		cleanupFixtures(page.request, headers, {
			groupNames: [GROUP, OTHER_GROUP, MODBUS_GROUP],
			connectionNames: [CONN, MODBUS_CONN]
		});

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage();
		await page.goto('/login');
		const token = await fetchAuthToken(page.request);
		await injectAuthToken(page, token);
		headers = { ...CSRF_HEADERS, Authorization: `Bearer ${token}` };
		await deleteViewers();
		await cleanup();

		const group = (name: string) => ({
			connection: CONN,
			name,
			periodMs: 1000,
			enabled: true,
			writable: true,
			publication: { rest: true, grpc: false, opcua: false, mcp: false, mqtt: false }
		});
		const tag = (groupName: string, name: string, address: string) => ({
			connection: CONN,
			group: groupName,
			name,
			address,
			dataType: 'u16',
			enabled: true,
			writeKind: 'normal'
		});
		const bundle = {
			version: 2,
			bundle: `e2e-read-only-${Date.now()}`,
			prune: false,
			connections: [
				{
					name: CONN,
					protocol: 'slmp',
					enabled: true,
					simulation: true,
					settings: { host: '127.0.0.1', port: 5007 }
				}
			],
			groups: [group(GROUP), group(OTHER_GROUP)],
			tags: [
				...MARKED.map((name, i) => tag(GROUP, name, `D${100 + i}`)),
				tag(GROUP, OPEN, 'D110'),
				tag(OTHER_GROUP, OTHER_MARKED, 'D120')
			]
		};
		const preview = await page.request.put('/api/config-bundle?dryRun=true', {
			headers,
			data: bundle
		});
		expect(preview.ok(), await preview.text()).toBe(true);
		const applied = await page.request.put('/api/config-bundle?dryRun=false', {
			headers: { ...headers, 'If-Match': preview.headers()['etag'] },
			data: bundle
		});
		expect(applied.ok(), await applied.text()).toBe(true);
		markReadOnly([...MARKED, OTHER_MARKED]);

		const groups = await listNames('/api/collection-groups');
		groupId = groups.find((g) => g.name === GROUP)!.id;
		otherGroupId = groups.find((g) => g.name === OTHER_GROUP)!.id;
		connId = (await listNames('/api/plc-connections')).find((c) => c.name === CONN)!.id;

		const modbus = (await send('post', '/api/plc-connections', {
			name: MODBUS_CONN,
			protocol: 'modbus-tcp',
			enabled: true,
			simulation: true,
			settings: { host: '127.0.0.1', port: 502, unit_id: 1 }
		})) as Named;
		modbusGroupId = (
			(await send('post', '/api/collection-groups', {
				name: MODBUS_GROUP,
				plcConnectionId: modbus.id,
				periodMs: 1000,
				enabled: true
			})) as Named
		).id;
		await send('post', '/api/tags', {
			name: INPUT,
			collectionGroupId: modbusGroupId,
			address: '30001',
			dataType: 'u16',
			decimals: 0,
			enabled: true,
			tagKind: 'plc'
		});
		page.on('request', (request) => {
			if (new URL(request.url()).pathname.endsWith('/clear-read-only')) clears++;
		});
	});

	test.afterAll(async () => {
		await deleteViewers();
		await cleanup();
		await page.close();
	});

	test('1. 書けない理由を一覧と編集に出す', async () => {
		await open(`group:${modbusGroupId}`);
		await expect(writableCell(INPUT)).toHaveText('いいえ（番地が読み取り専用）');
		await expect(count()).toBeHidden();
		await page.getByRole('gridcell', { name: INPUT, exact: true }).click();
		await expect(
			page
				.getByRole('complementary', { name: `${INPUT} を編集` })
				.locator('.confirm-panel dd')
				.last()
		).toHaveText('不許可（番地が読み取り専用）');

		await open(`group:${groupId}`);
		await expect(writableCell(MARKED[0])).toHaveText(`いいえ（${MARK}）`);
		await expect(writableCell(OPEN)).toHaveText('はい');
	});

	test('2. 「読み取り専用」がツリーと見出しに、許可の切り替えで出て消える', async () => {
		await open(`group:${groupId}`, 'settings');
		await expect(badge()).toBeHidden();
		await expect(treeRow()).not.toHaveAccessibleName(/読み取り専用/);
		await toggle().click();
		await dialog().getByRole('button', { name: '読み取り専用にする' }).click();
		await expect(badge()).toHaveText('読み取り専用');
		await expect(treeRow()).toHaveAccessibleName(`${GROUP} (5) 1000ms 読み取り専用`);
		await expect(treeRow()).toContainText('読み取り専用');
		await page.getByRole('tab', { name: 'タグ一覧' }).click();
		// グループが理由なら、理由は書かない（印のあるタグも同じ）。
		await expect(writableCell(OPEN)).toHaveText('いいえ');
		await expect(writableCell(MARKED[0])).toHaveText('いいえ');
		await expect(count()).toHaveText(`${MARK} ${MARKED.length} 件`);

		await page.goto(`/tags?target=connection:${connId}&tab=settings`);
		await expect(
			page.locator('.settings-group-list li').filter({ hasText: GROUP }).locator('.hint')
		).toHaveText('1000ms・読み取り専用');

		await open(`group:${groupId}`, 'settings');
		await toggle().click();
		await dialog().getByRole('button', { name: '許可する' }).click();
		await expect(badge()).toBeHidden();
		await expect(treeRow()).not.toHaveAccessibleName(/読み取り専用/);
	});

	test('3. 件数を押すと、グループを選んで設定へ移る。1 グループなら直接開く', async () => {
		await open(`connection:${connId}`);
		await expect(count()).toHaveText(`${MARK} ${MARKED.length + 1} 件`);
		await count().click();
		await page.getByRole('menuitem', { name: `${CONN} / ${OTHER_GROUP}（1 件）` }).click();
		await expect(page).toHaveURL(new RegExp(`target=group(:|%3A)${otherGroupId}&tab=settings`));
		await expect(section()).toContainText(`${MARK} 1 件`);

		// 編集の途中なら、破棄の確認を断ると移らない。
		await open(`group:${groupId}`);
		await page.getByRole('gridcell', { name: OPEN, exact: true }).click();
		const pane = page.getByRole('complementary', { name: `${OPEN} を編集` });
		await pane.getByLabel('名前').fill('e2e-ro-unsaved');
		page.once('dialog', (d) => void d.dismiss());
		await count().click();
		await expect(pane.getByLabel('名前')).toHaveValue('e2e-ro-unsaved');
		page.once('dialog', (d) => void d.accept());
		await count().click();
		await expect(section()).toBeVisible();
	});

	test('4. 選んだタグだけ印を外す。取り消すと何も送らない', async () => {
		await open(`group:${groupId}`, 'settings');
		await expect(section()).toContainText(`${MARK} ${MARKED.length} 件`);
		await expect(clearButton()).toBeDisabled();
		const all = section().getByRole('checkbox', { name: 'すべて選ぶ' });
		await all.check();
		await expect(section().getByRole('checkbox', { checked: true })).toHaveCount(5);
		await all.uncheck();
		await expect(clearButton()).toBeDisabled();

		await pick(MARKED[0]);
		await clearButton().click();
		await expect(dialog()).toContainText('書けるようになるタグ 1 件');
		await expect(dialog()).toContainText(MARKED[0]);
		await expect(dialog()).toContainText('書込みに使える公開中の経路: REST');
		await expect(dialog()).toContainText('元に戻せません');
		await dialog().getByRole('button', { name: 'キャンセル' }).click();
		await expect(clearButton()).toBeEnabled();
		expect(clears).toBe(0);

		await clearButton().click();
		await dialog().getByRole('button', { name: '合わせる' }).click();
		await expect(section()).toContainText(`${MARK} ${MARKED.length - 1} 件`);
		await expect(clearButton()).toBeDisabled();
		expect(clears).toBe(1);
		await page.getByRole('tab', { name: 'タグ一覧' }).click();
		await expect(writableCell(MARKED[0])).toHaveText('はい');
		await expect(writableCell(MARKED[1])).toHaveText(`いいえ（${MARK}）`);
		await expect(count()).toHaveText(`${MARK} ${MARKED.length - 1} 件`);
	});

	test('5. 確認の間に内容が変わると 409 で外さず、理由と最新を出す', async () => {
		await open(`group:${groupId}`, 'settings');
		await pick(MARKED[1]);
		await clearButton().click();
		await expect(dialog()).toBeVisible();
		await changeElsewhere(groupId, { writable: false });
		await dialog().getByRole('button', { name: '合わせる' }).click();
		await expect(panel().getByRole('alert')).toContainText('変わりました');
		await expect(toggle()).not.toBeChecked();
		await expect(section()).toContainText(`${MARK} ${MARKED.length - 1} 件`);
		expect(clears).toBe(2);
	});

	test('6. 選んだ印がほかの所で外れていたら、確認を出さずに知らせる', async () => {
		await open(`group:${groupId}`, 'settings');
		await pick(MARKED[1], MARKED[2]);
		const id = (await listNames('/api/tags')).find((t) => t.name === MARKED[1])!.id;
		await changeElsewhere(groupId, { tagIds: [id] });
		await clearButton().click();
		await expect(panel().getByRole('alert')).toContainText('変わりました');
		await expect(section()).toContainText(`${MARK} ${MARKED.length - 2} 件`);
		await expect(dialog()).toBeHidden();
	});

	test('7. 許可していないグループでも外せるが、書けるのは許可した後', async () => {
		await open(`group:${groupId}`, 'settings');
		await expect(toggle()).not.toBeChecked();
		await section().getByRole('checkbox', { name: 'すべて選ぶ' }).check();
		await clearButton().click();
		await expect(dialog()).toContainText('今は読み取り専用のままです');
		await expect(dialog()).not.toContainText('公開中の経路');
		await dialog().getByRole('button', { name: '合わせる' }).click();
		await expect(section()).toBeHidden();
		await page.getByRole('tab', { name: 'タグ一覧' }).click();
		await expect(count()).toBeHidden();
		await expect(writableCell(MARKED[2])).toHaveText('いいえ');
		await page.getByRole('tab', { name: '設定' }).click();
		await toggle().click();
		await dialog().getByRole('button', { name: '許可する' }).click();
		await expect(toggle()).toBeChecked();
		await page.getByRole('tab', { name: 'タグ一覧' }).click();
		await expect(writableCell(MARKED[2])).toHaveText('はい');
	});

	test('8. 閲覧者には件数と名前だけを見せる', async ({ browser }) => {
		const username = `${VIEWER_PREFIX}${Date.now()}`;
		const password = 'E2eReadOnly1';
		await send('post', '/api/users', {
			username,
			password,
			displayName: 'E2E 閲覧者',
			role: 'viewer'
		});
		const context = await browser.newContext();
		try {
			const viewer = await context.newPage();
			await viewer.goto('/login');
			const login = await viewer.request.post('/api/auth/login', {
				headers: CSRF_HEADERS,
				data: { username, password }
			});
			const { token } = (await login.json()) as { token: string };
			await injectAuthToken(viewer, token);
			await viewer.goto(`/tags?target=connection:${connId}`);
			await viewer.getByTestId('tag-read-only-marks').click();
			const marks = viewer.getByRole('group', { name: MARK });
			await expect(marks).toContainText(`${MARK} 1 件`);
			await expect(marks).toContainText(OTHER_MARKED);
			await expect(marks.getByRole('checkbox')).toHaveCount(0);
			await expect(marks.getByRole('button')).toHaveCount(0);
		} finally {
			await context.close();
		}
	});
});
