/**
 * 「表示グループ」ページ（`/groups`、#393 = #524 の段階 1）の E2E 固定。
 * 画面は 3 ペイン（#1179 PR6a: 左の一覧・中央の「ペン」「設定」タブ・右のペン設定）。操作は
 * `display-groups-page.ts` の helper に寄せてある。
 *
 * 固定したい受入条件:
 * 1. 表示グループを作成できる（名前・表示種別・トレンドの既定時間窓・ペン 2 本・
 *    ペンの色）。ペンのタグは右ペインのタグ選択（検索 → 追加、#1179 PR6b）で入れる。
 *    各ペンには記録計の側のしきい値（#532）が読み取り専用で出る（このスペックの
 *    タグはしきい値が無いので「しきい値なし」）。
 * 2. 再読み込みしても、作った内容がそのまま開ける（サーバーに保存されている）。
 * 3. 編集（種別の変更・ペンを外す）を保存し、再読み込み後も残る。
 * 4. ペンに割り当てたタグは削除できず、理由に参照元のグループ名が出る
 *    （§3.7.9 の 8。REST で確かめる）。
 * 5. 編集中に別の画面へ移ると確認が出る（#508 の未保存の確認）。「留まる」で
 *    入力が残る。
 * 6. 削除すると一覧から消え、再読み込みしても戻らない。外したあとはタグも消せる。
 *
 * ファイル名について: 管理者アカウントは `smoke.spec.ts` が作るので、辞書順で
 * それより後、かつログアウトで終わる `user-unsaved-changes.spec.ts` より前に
 * なる名前にする（`user-d...`）。
 *
 * フィクスチャ（PLC 接続・収集グループ・タグ 2 本）は REST で作り、`beforeAll`
 * の先頭と `afterAll` の両方で名前から掃除する（チェックリスト §3）。表示
 * グループを先に消さないとタグを消せない（4 の拒否）ので、掃除もその順。
 */
import { expect, test, type APIRequestContext, type Dialog, type Page } from '@playwright/test';
import {
	addGroupButton,
	addTagBySearch,
	center as centerPane,
	closeTagPicker,
	groupButton,
	openGroupSettings,
	openPen,
	openPensTab,
	openSettingsTab,
	tagPicker
} from './display-groups-page';

const ADMIN_USERNAME = 'e2e-admin';
const ADMIN_PASSWORD = 'E2eAdminPass1';
const CSRF_HEADERS = { 'X-Banto-Client': 'banto' };
type ApiHeaders = Record<string, string>;

const CONNECTION_NAME = 'E2E-DG-PLC';
const COLLECTION_GROUP_NAME = 'E2E-DG-収集';
const TAG_A = 'E2E-DG-タグA';
const TAG_B = 'E2E-DG-タグB';
const GROUP_NAME = 'E2E-DG-ライン1';
const CONFIRM_MESSAGE = '保存していない変更があります。変更を破棄してこの画面から移動しますか？';

interface NamedRow {
	id: number;
	name: string;
}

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

async function getList(
	request: APIRequestContext,
	headers: ApiHeaders,
	url: string
): Promise<NamedRow[]> {
	const res = await request.get(url, { headers });
	if (!res.ok()) throw new Error(`GET ${url} が ${res.status()}: ${await res.text()}`);
	return (await res.json()) as NamedRow[];
}

async function postJson(
	request: APIRequestContext,
	headers: ApiHeaders,
	url: string,
	data: unknown
): Promise<NamedRow> {
	const res = await request.post(url, { headers, data });
	if (!res.ok()) throw new Error(`POST ${url} が ${res.status()}: ${await res.text()}`);
	return (await res.json()) as NamedRow;
}

/** このスペックが作ったものを名前で探して消す（表示グループ → タグ → 収集グループ → 接続）。 */
async function cleanupFixtures(request: APIRequestContext, headers: ApiHeaders): Promise<void> {
	const failures: string[] = [];
	const deleteByName = async (listUrl: string, names: string[]): Promise<void> => {
		try {
			const rows = await getList(request, headers, listUrl);
			for (const row of rows.filter((r) => names.includes(r.name))) {
				const res = await request.delete(`${listUrl}/${row.id}`, { headers });
				if (res.status() !== 204 && res.status() !== 404) {
					failures.push(`DELETE ${listUrl}/${row.id} が ${res.status()}: ${await res.text()}`);
				}
			}
		} catch (err) {
			failures.push(err instanceof Error ? err.message : String(err));
		}
	};
	await deleteByName('/api/display-groups', [GROUP_NAME]);
	await deleteByName('/api/tags', [TAG_A, TAG_B]);
	await deleteByName('/api/collection-groups', [COLLECTION_GROUP_NAME]);
	await deleteByName('/api/plc-connections', [CONNECTION_NAME]);
	if (failures.length > 0) throw new Error(`掃除に失敗しました:\n${failures.join('\n')}`);
}

test.describe.serial('chronogazer 「表示グループ」ページ（#393）', () => {
	let page: Page;
	let headers: ApiHeaders;
	let tagAId: number;
	let dialogs: string[] = [];
	let answer: 'stay' | 'leave' = 'leave';

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage();
		// #1159: ChronoGazer の既定はメニューバーなので、サイドバーのナビを前提にするこの spec は
		// サイドバー表示を選んでおく（保存先は admin-template・Hub と同じ localStorage `banto.navLayout`）。
		await page.addInitScript(() => localStorage.setItem('banto.navLayout', 'sidebar'));
		page.on('dialog', (dialog: Dialog) => {
			dialogs.push(dialog.message());
			void (answer === 'leave' ? dialog.accept() : dialog.dismiss());
		});
		headers = await fetchApiHeaders(page.request);
		await cleanupFixtures(page.request, headers);

		const conn = await postJson(page.request, headers, '/api/plc-connections', {
			name: CONNECTION_NAME,
			protocol: 'modbus-tcp',
			enabled: false,
			settings: { host: '127.0.0.1', port: 502, unit_id: 1 }
		});
		const group = await postJson(page.request, headers, '/api/collection-groups', {
			name: COLLECTION_GROUP_NAME,
			plcConnectionId: conn.id,
			periodMs: 1000,
			enabled: true
		});
		for (const [name, address] of [
			[TAG_A, '40001'],
			[TAG_B, '40002']
		]) {
			const tag = await postJson(page.request, headers, '/api/tags', {
				name,
				collectionGroupId: group.id,
				address,
				dataType: 'u16',
				decimals: 0,
				enabled: true
			});
			if (name === TAG_A) tagAId = tag.id;
		}

		await page.goto('/login');
		await page.getByLabel('ユーザー名').fill(ADMIN_USERNAME);
		await page.getByLabel('パスワード').fill(ADMIN_PASSWORD);
		await page.getByRole('button', { name: 'ログイン' }).click();
		await expect(page).toHaveURL(/\/monitor$/);
	});

	test.afterAll(async () => {
		try {
			await cleanupFixtures(page.request, headers);
		} finally {
			await page.close();
		}
	});

	test.beforeEach(() => {
		dialogs = [];
		answer = 'leave';
	});

	const center = () => centerPane(page);

	test('1. 表示グループを作成できる（ペン 2 本・種別・時間窓・色、しきい値は読み取り専用）', async () => {
		await page
			.locator('aside nav')
			.getByRole('link', { name: /表示グループ/ })
			.click();
		await expect(page).toHaveURL(/\/groups$/);
		await expect(page.getByRole('heading', { level: 2, name: '表示グループ' })).toBeVisible();

		// 追加を押すと、中央に新規作成の下書きが「設定」タブで開く（URL は ?group=new&tab=settings）。
		await addGroupButton(page).click();
		await expect(page).toHaveURL(/\?group=new&tab=settings$/);
		await center().getByLabel('名前').fill(GROUP_NAME);
		await center().getByLabel('表示種別').selectOption({ label: 'トレンド' });
		await center().getByLabel('既定の時間窓').selectOption({ label: '30 分' });

		// ペンは「ペン」タブで追加する。追加したペンの設定が右ペインに開く。
		await openPensTab(page);
		await addTagBySearch(page, TAG_A);
		await addTagBySearch(page, TAG_B);
		await expect(tagPicker(page).getByTestId('pen-tag-picker-title')).toContainText(
			'追加先: 新しい表示グループ'
		);
		await closeTagPicker(page);
		const pane2 = await openPen(page, 2);
		await pane2.getByLabel('ペン 2 の色').selectOption({ label: '色 5' });
		await expect(center().getByText('しきい値: しきい値なし')).toHaveCount(2);
		await expect(center().locator('.banto-unsaved')).toHaveText('未保存の変更があります');

		await center().getByRole('button', { name: '作成', exact: true }).click();
		await expect(groupButton(page, GROUP_NAME)).toContainText('トレンド・ペン 2 本');
		await expect(center().locator('.banto-unsaved')).toHaveCount(0);
		// 作ったグループが選ばれ、URL は ?group=<id> に置き換わる。
		await expect(page).toHaveURL(/\?group=\d+$/);
	});

	test('2. 再読み込みしても作った内容のまま開ける', async () => {
		await page.reload();
		await openGroupSettings(page, GROUP_NAME);
		await expect(center().getByLabel('表示種別')).toHaveValue('trend');
		await expect(center().getByLabel('既定の時間窓')).toHaveValue('1800');
		await openPensTab(page);
		const pane1 = await openPen(page, 1);
		await expect(pane1.getByTestId('pen-current-tag')).toContainText(TAG_A);
		const pane2 = await openPen(page, 2);
		await expect(pane2.getByTestId('pen-current-tag')).toContainText(TAG_B);
		await expect(pane2.getByLabel('ペン 2 の色')).toHaveValue('5');
	});

	// #1231 PR 2b: ヒストリカル画面は共通の部品 `TrendChart` で描く。作ったグループのペンが
	// 図（role="application"）と凡例（押せない一覧）に出ることだけを見る
	// （記録は無いので線は出ない）。終わったら表示グループのページへ戻し、次の試験の前提を保つ。
	test('2-2. ヒストリカル画面で、作ったグループが共通のトレンドの図で開く', async () => {
		await page
			.locator('aside nav')
			.getByRole('link', { name: /ヒストリカル/ })
			.click();
		await expect(page).toHaveURL(/\/historical/);
		await page.getByRole('tab', { name: GROUP_NAME }).click();
		await expect(page).toHaveURL(/\/historical\?group=\d+&from=\d+&to=\d+$/);
		await expect(
			page.getByRole('application', { name: `${GROUP_NAME} のヒストリカル` })
		).toBeVisible();
		const legend = page.getByRole('list', { name: 'ペン' });
		await expect(legend.getByRole('listitem')).toHaveCount(2);
		await expect(legend.getByText(new RegExp(TAG_A))).toBeVisible();

		await page
			.locator('aside nav')
			.getByRole('link', { name: /表示グループ/ })
			.click();
		await expect(page).toHaveURL(/\/groups/);
		await openGroupSettings(page, GROUP_NAME);
	});

	test('3. 編集（種別を計器へ・ペン 2 を外す）を保存し、再読み込み後も残る', async () => {
		await openSettingsTab(page);
		await center().getByLabel('表示種別').selectOption({ label: '計器' });
		await expect(center().getByLabel('既定の時間窓')).toHaveCount(0);
		await openPensTab(page);
		await center().getByRole('button', { name: 'ペン 2 を外す' }).click();
		await center().getByRole('button', { name: '保存', exact: true }).click();
		await expect(groupButton(page, GROUP_NAME)).toContainText('計器・ペン 1 本');

		await page.reload();
		await openGroupSettings(page, GROUP_NAME);
		await expect(center().getByLabel('表示種別')).toHaveValue('gauge');
		await openPensTab(page);
		const pane1 = await openPen(page, 1);
		await expect(pane1.getByTestId('pen-current-tag')).toContainText(TAG_A);
		await expect(page.getByTestId('display-group-pen-2')).toHaveCount(0);
	});

	test('4. ペンに割り当てたタグは削除できず、参照元のグループ名が理由に出る', async () => {
		const res = await page.request.delete(`/api/tags/${tagAId}`, { headers });
		expect(res.status(), await res.text()).toBeGreaterThanOrEqual(400);
		const body = (await res.json()) as {
			kind: string;
			field_errors: { field: string; message: string }[];
		};
		expect(body.kind).toBe('validation');
		expect(body.field_errors[0].field).toBe('displayGroups');
		expect(body.field_errors[0].message).toContain(`「${GROUP_NAME}」`);
		const still = await page.request.get(`/api/tags/${tagAId}`, { headers });
		expect(still.status()).toBe(200);
	});

	test('5. 編集中に別の画面へ移ると確認が出て、「留まる」で入力が残る', async () => {
		answer = 'stay';
		await openSettingsTab(page);
		await center().getByLabel('名前').fill(`${GROUP_NAME}-未保存`);
		await page.locator('aside nav').getByRole('link', { name: /監視/ }).click();
		await expect.poll(() => dialogs).toEqual([CONFIRM_MESSAGE]);
		await expect(page).toHaveURL(/\/groups\?group=\d+&tab=settings$/);
		await expect(center().getByLabel('名前')).toHaveValue(`${GROUP_NAME}-未保存`);

		await center().getByRole('button', { name: '変更を取り消す' }).click();
		await expect(center().getByLabel('名前')).toHaveValue(GROUP_NAME);
		await expect(center().locator('.banto-unsaved')).toHaveCount(0);
	});

	// banto v17 からエラーの通知は閉じるまで残る。積もっても「保存」「削除」を覆わない
	// （`@banto-industrial/toast-clearance`）。サーバーの拒否は route で作り、何も変えない。
	test('5-2. 消えないエラーが積もっても、保存・取り消し・削除を押せて、通知も閉じられる', async () => {
		const viewport = page.viewportSize()!;
		const url = /\/api\/display-groups\/\d+$/;
		const refused: string[] = [];
		await page.route(url, async (route) => {
			const method = route.request().method();
			if (method !== 'PUT' && method !== 'DELETE') return route.continue();
			refused.push(method);
			await route.fulfill({
				status: 400,
				json: {
					kind: 'validation',
					field_errors: [1, 2, 3].map((n) => ({
						field: 'e2e',
						message: `E2E の拒否 ${method} ${n}。`.repeat(4)
					}))
				}
			});
		});
		try {
			await openSettingsTab(page);
			await page.setViewportSize({ width: 640, height: 720 });
			const save = center().getByRole('button', { name: '保存', exact: true });
			const discard = center().getByRole('button', { name: '変更を取り消す' });
			const remove = center().getByRole('button', { name: '削除', exact: true });
			const toasts = page.locator('[data-toast-id]');
			/** 真ん中を通知に覆われているボタンの数。 */
			const covered = async () => {
				const hits = await Promise.all(
					[save, discard, remove].map((button) =>
						button.evaluate((el) => {
							const { x, y, width, height } = el.getBoundingClientRect();
							const top = document.elementFromPoint(x + width / 2, y + height / 2);
							return !!top?.closest('[data-toast-id]');
						})
					)
				);
				return hits.filter(Boolean).length;
			};

			await save.click();
			await expect(toasts).toHaveCount(3);
			await expect.poll(covered).toBe(0);
			await remove.click();
			await expect(toasts).toHaveCount(4);
			await expect.poll(covered).toBe(0);
			// 積もったまま、もう一度それぞれを押せる（`click` は重なりがあれば待って落ちる）。
			await save.click();
			await expect.poll(() => refused).toEqual(['PUT', 'DELETE', 'PUT']);
			await expect(save).toBeEnabled();
			await center().getByLabel('名前').fill(`${GROUP_NAME}-未保存`);
			await discard.click();
			await expect(center().getByLabel('名前')).toHaveValue(GROUP_NAME);
			await remove.click();
			await expect.poll(() => refused).toEqual(['PUT', 'DELETE', 'PUT', 'DELETE']);

			await expect(toasts).toHaveCount(4);
			for (let left = 3; left >= 0; left -= 1) {
				await toasts.last().getByRole('button', { name: '閉じる' }).click();
				await expect(toasts).toHaveCount(left);
			}
		} finally {
			await page.unroute(url);
			await page.setViewportSize(viewport);
		}
		await expect(groupButton(page, GROUP_NAME)).toBeVisible();
	});

	test('6. 削除すると一覧から消え、再読み込みしても戻らない。外したタグは消せる', async () => {
		answer = 'leave';
		await openSettingsTab(page);
		await center().getByRole('button', { name: '削除', exact: true }).click();
		await expect(groupButton(page, GROUP_NAME)).toHaveCount(0);
		expect(dialogs).toEqual([`${GROUP_NAME} を削除しますか？`]);

		await page.reload();
		await expect(page.getByRole('heading', { level: 2, name: '表示グループ' })).toBeVisible();
		await expect(addGroupButton(page)).toBeEnabled();
		await expect(groupButton(page, GROUP_NAME)).toHaveCount(0);

		const res = await page.request.delete(`/api/tags/${tagAId}`, { headers });
		expect(res.status(), await res.text()).toBe(204);
	});

	test('7. 名前が空のまま「ペン」タブから作成すると、エラーのある「設定」タブへ切り替わる', async () => {
		await addGroupButton(page).click();
		await expect(page).toHaveURL(/\?group=new&tab=settings$/);
		await openPensTab(page);
		await addTagBySearch(page, TAG_B);

		await center().getByRole('button', { name: '作成', exact: true }).click();
		// サーバーが空の名前を拒み、名前の欄のエラーがあるタブへ移る（URL も追従）。
		await expect(page.getByRole('tab', { name: '設定', exact: true })).toHaveAttribute(
			'aria-selected',
			'true'
		);
		await expect(page).toHaveURL(/\?group=new&tab=settings$/);
		await expect(center().getByLabel('名前')).toBeVisible();
		await expect(center().getByTestId('display-group-error-tabs')).toContainText('設定');
		await expect(center().locator('.field-error').first()).toBeVisible();
	});
});
