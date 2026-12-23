/**
 * ChronoGazer public-viewer (閲覧公開) E2E (#507; mirrors upstream banto's
 * e2e/tests-public-viewer/public-viewer.spec.ts, ADR-0012 / I2b #499).
 *
 * Runs against the `banto-serve` that `public-viewer.playwright.config.ts`
 * starts with `BANTO_VIEWER_PUBLIC=1` (own port 8804, own fresh DB). One
 * shared page in file order: the admin is made by `banto-serve create-admin` before the server starts
 * (banto v8), and scenario 4 signs in as it - later state builds on that.
 *
 * What it proves end to end on the real REST path:
 *   1. without logging in, the allowed screens (監視・自由トレンド・ヒストリカル・イベント)
 *      open as the synthetic viewer, with no redirect loop (the guard in
 *      `apps/chronogazer/src/routes/(app)/+layout.ts`; SvelteKit 3's
 *      `resolve('')` trap, #506);
 *   2. the other screens (記録・ユーザー管理・監査ログ・設定) are not
 *      opened - the guard sends them to the first allowed screen (監視). They
 *      are not redirected to /login: the viewer session is already confirmed,
 *      and only an unconfirmed session goes to /login;
 *   3. the sidebar lists only the allowed items;
 *   4. "ログイン" leads to the login screen and signing in switches to a
 *      normal session (full nav, ログアウト instead of ログイン, and the
 *      restricted screens open);
 *   5. (R1-D の D-4) 監視画面の 4 種（デジタル・バー・計器・トレンド）が閲覧者にも
 *      値付きで描かれ、読み取り専用である（本文に設定画面へのリンクを 1 つも
 *      出さない）。表示グループ・タグは scenario 4 で作った管理者が REST で作り、
 *      閲覧者はログインしていない別のブラウザコンテキストで開く。値の出どころは
 *      製品の接続単位シミュレーション（`simulation: true`、#413）- この config は
 *      開発用 PLC を起動しない（シミュレーションの値は記録されないが、現在値と
 *      トレンドの追従には足りる）。
 *
 * No `waitForTimeout`/`sleep`: every wait is a locator auto-retry.
 */
import { randomUUID } from 'node:crypto';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { RUN_DIR_ENV, RUN_TOKEN_ENV, ownsRunDir } from '../chronogazer-e2e-run-dir';

const ADMIN_USERNAME = 'pv-admin';
const ADMIN_PASSWORD = 'E2ePvAdminPass1';

const ALLOWED = [
	{ path: '/monitor', label: '監視' },
	{ path: '/free-trends', label: '自由トレンド' },
	{ path: '/historical', label: 'ヒストリカル' },
	{ path: '/events', label: 'イベント' }
] as const;

const RESTRICTED = [
	{ path: '/tags', label: '記録' },
	{ path: '/users', label: 'ユーザー管理' },
	{ path: '/audit-log', label: '監査ログ' },
	{ path: '/settings', label: '設定' }
] as const;

const CSRF_HEADERS = { 'X-Banto-Client': 'banto' };
type ApiHeaders = Record<string, string>;

// scenario 5 のフィクスチャ。名前で掃除する（CI の再試行は同じ DB で走る）。
const PV_CONNECTION = 'PV-シミュレーション';
const PV_COLLECTION_GROUP = 'PV-収集';
const PV_TAG_SCALED = 'PV-工学値';
const PV_TAG_UNSET = 'PV-レンジなし';
const PV_TAG_INVALID = 'PV-設定不正';
const PV_FREE_TREND = 'PV-自由トレンド';
const PV_GROUPS = [
	{ name: 'PV-デジタル', kind: 'digital' },
	{ name: 'PV-バー', kind: 'bar' },
	{ name: 'PV-計器', kind: 'gauge' },
	{ name: 'PV-トレンド', kind: 'trend' }
] as const;

interface NamedRow {
	id: number;
	name: string;
}

async function adminHeaders(request: APIRequestContext): Promise<ApiHeaders> {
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

async function postJson<T>(
	request: APIRequestContext,
	headers: ApiHeaders,
	url: string,
	data: unknown
): Promise<T> {
	const res = await request.post(url, { headers, data });
	if (!res.ok()) throw new Error(`POST ${url} が ${res.status()}: ${await res.text()}`);
	return (await res.json()) as T;
}

/** 収集を止め、scenario 5 のものを依存の逆順に消す（無ければ何もしない）。 */
async function cleanupMonitorFixtures(
	request: APIRequestContext,
	headers: ApiHeaders
): Promise<void> {
	const stop = await request.post('/api/collect/stop', { headers });
	expect(stop.ok(), `POST /api/collect/stop が ${stop.status()}`).toBe(true);
	const deleteByName = async (listUrl: string, names: readonly string[]): Promise<void> => {
		const list = await request.get(listUrl, { headers });
		expect(list.ok(), `GET ${listUrl} が ${list.status()}`).toBe(true);
		for (const row of ((await list.json()) as NamedRow[]).filter((r) => names.includes(r.name))) {
			const res = await request.delete(`${listUrl}/${row.id}`, { headers });
			expect([204, 404], `DELETE ${listUrl}/${row.id}`).toContain(res.status());
		}
	};
	await deleteByName('/api/free-trends', [PV_FREE_TREND]);
	await deleteByName(
		'/api/display-groups',
		PV_GROUPS.map((g) => g.name)
	);
	await deleteByName('/api/tags', [PV_TAG_SCALED, PV_TAG_UNSET, PV_TAG_INVALID]);
	await deleteByName('/api/collection-groups', [PV_COLLECTION_GROUP]);
	await deleteByName('/api/plc-connections', [PV_CONNECTION]);
}

/** The header's "ログイン" button that replaces "ログアウト" for the synthetic viewer. */
function loginButton(page: Page) {
	return page.getByRole('banner').getByRole('button', { name: 'ログイン' });
}

/** A sidebar link. Its accessible name is "<icon> <label>" - match the whole name. */
function navLink(page: Page, label: string) {
	return page
		.getByRole('navigation')
		.getByRole('link', { name: new RegExp(String.raw`^\S+ ${label}$`) });
}

test.describe.serial('ChronoGazer viewer-public mode', () => {
	let page: Page;
	let monitorFixturesCreated = false;

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage();
		// #1159: ChronoGazer の既定はメニューバーなので、サイドバーのナビを前提にするこの spec は
		// サイドバー表示を選んでおく（保存先は admin-template・Hub と同じ localStorage `banto.navLayout`）。
		await page.addInitScript(() => localStorage.setItem('banto.navLayout', 'sidebar'));
	});

	test.afterAll(async () => {
		// scenario 5 が収集を始めていたら止めて消す（scenario 5 まで来ていなければ
		// 何もしない）。
		if (page && monitorFixturesCreated) {
			await cleanupMonitorFixtures(page.request, await adminHeaders(page.request));
		}
		await page?.close();
	});

	test('1. the allowed screens open without logging in, with no redirect loop', async () => {
		for (const { path, label } of ALLOWED) {
			await page.goto(path);
			// A loop would never settle on the URL (the guard bounces every
			// path to the first entry); `toHaveURL` fails on the first miss.
			await expect(page).toHaveURL(new RegExp(`${path}$`));
			await expect(page.getByRole('heading', { level: 2, name: label })).toBeVisible();
			// Synthetic session: ログイン instead of ログアウト.
			await expect(loginButton(page)).toBeVisible();
			await expect(page.getByRole('button', { name: 'ログアウト' })).toHaveCount(0);
		}
		// The in-app path (sidebar click) is allowed too.
		await navLink(page, '監視').click();
		await expect(page).toHaveURL(/\/monitor$/);
	});

	test('2. the restricted screens are not opened: the guard sends them to 監視', async () => {
		for (const { path } of RESTRICTED) {
			await page.goto(path);
			await expect(page).toHaveURL(/\/monitor$/);
			await expect(page.getByRole('heading', { level: 2, name: '監視' })).toBeVisible();
			await expect(loginButton(page)).toBeVisible();
		}
	});

	test('3. the sidebar shows only the allowed items', async () => {
		await page.goto('/monitor');
		for (const { label } of ALLOWED) {
			await expect(navLink(page, label)).toBeVisible();
		}
		for (const { label } of RESTRICTED) {
			await expect(navLink(page, label)).toHaveCount(0);
		}
		await expect(page.getByRole('navigation').getByRole('link')).toHaveCount(ALLOWED.length);
		// R1-D: 監視画面の本体（表示グループの一覧の読み取り）まで閲覧者として届く。
		// 一覧の取得に失敗すると「読み込めませんでした」になり、この空状態は出ない。
		// 編集者向けの表示グループへのリンクは、本文にも（サイドバーと同じく）出さない。
		await expect(page.getByText('表示グループが未設定です')).toBeVisible();
		await expect(page.getByRole('link', { name: '表示グループ' })).toHaveCount(0);

		// 自由トレンド（#1207・#1231 PR 8b2a）: 閲覧公開は開くだけ。作る・編集するボタンを出さない。
		await page.goto('/free-trends');
		await expect(page.getByText('保存された自由トレンドはありません')).toBeVisible();
		await expect(page.getByTestId('free-trend-new')).toHaveCount(0);
		await expect(page.getByTestId('free-trend-edit')).toHaveCount(0);
	});

	test('4. "ログイン" leads to the login screen; signing in switches to a normal session', async () => {
		await loginButton(page).click();
		await expect(page).toHaveURL(/\/login$/);

		// banto v8: no setup form. The admin was made by `banto-serve create-admin` before the
		// server started (public-viewer.playwright.config.ts), so this is the login form.
		// Scenarios 1-3 are unaffected by the account - an anonymous visit is still the
		// synthetic viewer while the flag is on.
		await expect(page.getByLabel('表示名')).toHaveCount(0);
		await page.getByLabel('ユーザー名').fill(ADMIN_USERNAME);
		await page.getByLabel('パスワード').fill(ADMIN_PASSWORD);
		await page.getByRole('button', { name: 'ログイン', exact: true }).click();

		await expect(page).toHaveURL(/\/monitor$/);
		await expect(page.getByRole('button', { name: 'ログアウト' })).toBeVisible();
		await expect(loginButton(page)).toHaveCount(0);
		// Full nav: every allowed and restricted item.
		for (const { label } of [...ALLOWED, ...RESTRICTED]) {
			await expect(navLink(page, label)).toBeVisible();
		}
		// A restricted screen now opens instead of bouncing, and survives a reload
		// (the restored session is the account, not a fresh viewer session).
		await page.goto('/users');
		await expect(page).toHaveURL(/\/users$/);
		await page.reload();
		await expect(page).toHaveURL(/\/users$/);
		await expect(page.getByRole('button', { name: 'ログアウト' })).toBeVisible();
	});

	test('5. 監視画面の 4 種が閲覧者にも値付きで描かれ、設定へのリンクを出さない', async ({
		browser
	}) => {
		const headers = await adminHeaders(page.request);
		await cleanupMonitorFixtures(page.request, headers);
		monitorFixturesCreated = true;
		const conn = await postJson<NamedRow>(page.request, headers, '/api/plc-connections', {
			name: PV_CONNECTION,
			protocol: 'modbus-tcp',
			// 到達しない TEST-NET（RFC 5737）。シミュレーションなので接続しに行かない。
			enabled: true,
			settings: { host: '192.0.2.1', port: 502, unit_id: 1 },
			simulation: true
		});
		const cg = await postJson<NamedRow>(page.request, headers, '/api/collection-groups', {
			name: PV_COLLECTION_GROUP,
			plcConnectionId: conn.id,
			periodMs: 500,
			enabled: true
		});
		const tagBase = { collectionGroupId: cg.id, dataType: 'u16', decimals: 0, enabled: true };
		// 工学値レンジのあるタグ（バー・計器が描ける）と、レンジの無いタグ（「レンジ未設定」。
		// 編集者には「記録」ページへのリンクが出るが、閲覧者には出さない）。
		const scaled = await postJson<NamedRow>(page.request, headers, '/api/tags', {
			...tagBase,
			name: PV_TAG_SCALED,
			address: '40001',
			unit: 'cnt',
			rawLo: 0,
			rawHi: 65535,
			engLo: 0,
			engHi: 65535
		});
		const unset = await postJson<NamedRow>(page.request, headers, '/api/tags', {
			...tagBase,
			name: PV_TAG_UNSET,
			address: '40002'
		});
		for (const { name, kind } of PV_GROUPS) {
			await postJson<NamedRow>(page.request, headers, '/api/display-groups', {
				name,
				kind,
				attributes: {},
				pens: [scaled.id, unset.id].map((tagId) => ({ tagId, colorSlot: null }))
			});
		}
		// #1323: 別セッションの管理者が残したメモを、公開閲覧者が読めることを確かめる。
		const noteText = '試運転の開始';
		await postJson(page.request, headers, '/api/trend-notes', {
			requestId: randomUUID(),
			tagId: scaled.id,
			timeMs: Date.now() - 10_000,
			text: noteText
		});
		// 設定不正のペン（自由トレンド）。REST は不正なアドレスを受け付けないので、
		// DB の行を直接書き換える（user-simulator-monitor.spec.ts と同じ）。
		const invalid = await postJson<NamedRow>(page.request, headers, '/api/tags', {
			...tagBase,
			name: PV_TAG_INVALID,
			address: '40003'
		});
		const runDir = process.env[RUN_DIR_ENV] ?? '';
		expect(ownsRunDir(runDir, process.env[RUN_TOKEN_ENV]), '一時ディレクトリの所有').toBe(true);
		const db = new DatabaseSync(path.join(runDir, 'chronogazer-e2e-public-viewer.sqlite3'));
		try {
			db.exec('PRAGMA busy_timeout = 5000');
			const result = db
				.prepare('UPDATE tags SET address = ? WHERE id = ?')
				.run('D3000', invalid.id);
			expect(Number(result.changes)).toBe(1);
		} finally {
			db.close();
		}
		const freeTrend = await postJson<NamedRow>(page.request, headers, '/api/free-trends', {
			name: PV_FREE_TREND,
			timeWindowSec: 300,
			pens: [{ tagId: scaled.id }, { tagId: invalid.id }]
		});
		const start = await page.request.post('/api/collect/start', { headers });
		expect(start.ok(), `POST /api/collect/start が ${start.status()}`).toBe(true);

		// ログインしていない別のコンテキスト = 閲覧公開の合成セッション。
		const context = await browser.newContext();
		try {
			const viewer = await context.newPage();
			await viewer.goto('/monitor');
			await expect(viewer).toHaveURL(/\/monitor$/);
			await expect(loginButton(viewer)).toBeVisible();
			const panel = viewer.getByRole('tabpanel');
			const cell = (name: string) => panel.getByRole('listitem').filter({ hasText: name });

			for (const { name, kind } of PV_GROUPS) {
				const tab = viewer.getByRole('tab', { name, exact: true });
				await tab.click();
				await expect(tab).toHaveAttribute('aria-selected', 'true');
				if (kind === 'trend') {
					const trend = panel.getByRole('region', { name: `${name} のトレンド表示` });
					await expect(trend).toBeVisible({ timeout: 20_000 });
					await expect(trend.locator('.bi-trend__line').first()).toHaveAttribute('d', /L/, {
						timeout: 20_000
					});
					const note = trend.getByRole('button', { name: new RegExp(noteText) });
					await expect(note).toBeVisible();
					await expect(trend.getByRole('button', { name: 'メモを追加' })).toHaveCount(0);
					await note.click();
					const history = viewer.getByRole('dialog', { name: 'トレンドのメモ' });
					await expect(history.locator('article p')).toHaveText(noteText);
					await expect(history.locator('article small')).toContainText('第 1 版');
					await expect(history.getByRole('button', { name: /訂正する|取り消す/ })).toHaveCount(0);
					await history.getByRole('button', { name: '閉じる' }).click();
				} else if (kind === 'gauge') {
					await expect(cell(PV_TAG_SCALED).locator('[role="img"]')).toHaveAttribute(
						'aria-label',
						new RegExp(`^${PV_TAG_SCALED} \\d+ cnt$`),
						{ timeout: 20_000 }
					);
					await expect(cell(PV_TAG_UNSET)).toContainText('レンジ未設定');
				} else if (kind === 'bar') {
					await expect(cell(PV_TAG_SCALED).locator('.fill')).toHaveCount(1, { timeout: 20_000 });
					await expect(cell(PV_TAG_SCALED).locator('.value')).toHaveText(/^\d+$/);
					await expect(cell(PV_TAG_UNSET)).toContainText('レンジ未設定');
				} else {
					await expect(cell(PV_TAG_SCALED).locator('.value')).toHaveText(/^\d+$/, {
						timeout: 20_000
					});
					await expect(cell(PV_TAG_SCALED)).toContainText('正常');
				}
				// 読み取り専用: 本文（タブの中）に設定画面（記録・表示グループ・収集の
				// 設定）へのリンクを 1 つも出さない。編集者ならレンジ未設定のタグに
				// 「記録」ページを開くリンクが出る（user-simulator-monitor.spec.ts のテスト 5・6）。
				await expect(panel.getByRole('link')).toHaveCount(0);
			}
			await expect(viewer.getByRole('button', { name: 'ログアウト' })).toHaveCount(0);

			// 自由トレンドの設定不正のペン: ログインした人（`page`）には「記録」への
			// リンクが出て、閲覧者には出ない。
			const fixLink = (target: Page) => target.getByRole('link', { name: '「記録」ページで直す' });
			for (const target of [page, viewer]) {
				await target.goto(`/free-trends?id=${freeTrend.id}`);
				await expect(target.getByText('設定不正（収集対象外）')).toBeVisible({ timeout: 20_000 });
			}
			await expect(fixLink(page)).toHaveAttribute('href', '/tags');
			await expect(fixLink(viewer)).toHaveCount(0);
		} finally {
			await context.close();
		}
	});
});
