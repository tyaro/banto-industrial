/**
 * Hub の `/tags` のデモ（docs/demo-pages-design.md §3.3・§6 の 3）。組み立てた成果物で、
 * 初期のタグが見える・値が出て変わる（「再接続中…」が出ない）・タグを 1 本追加・編集・削除して
 * 一覧に反映される。その間、本物の `/api`・WebSocket・ほかのオリジンへの送信が 0 件で、
 * 模擬に口の無い `/api` も 0 件（画面の操作で警告が出ない）。
 */
import { expect, test, type Page } from '@playwright/test';
import { BANNER, recordTraffic, SITE } from './helpers';

test.use({ viewport: { width: 1280, height: 720 } });

/** 削除の取り消しの猶予（`deferredDeleteCore.ts` の `UNDO_WINDOW_MS`）。 */
const UNDO_WINDOW_MS = 6000;
const TAGS_URL = `${SITE}/hub/tags`;

/** ツリーのグループ行（アクセシブル名は「名前 (件数) 周期」）。 */
function groupNode(page: Page, name: string) {
	return page.getByRole('tree').getByRole('treeitem', { name: new RegExp(`^${name} \\(`) });
}

/** 外部名で引いた行（アドレス・単位など、ほかの列も含む）。 */
function row(page: Page, name: string) {
	return page.getByRole('row').filter({ has: page.getByRole('gridcell', { name, exact: true }) });
}

/** 行の「現在値」の列のセルだけ（列見出しの位置で引く。アドレスの数字に当たらないように）。 */
async function valueCellText(page: Page, name: string): Promise<string> {
	const headers = await page.getByRole('columnheader').allInnerTexts();
	const index = headers.findIndex((h) => h.includes('現在値'));
	expect(index, '「現在値」の列見出し').toBeGreaterThanOrEqual(0);
	return row(page, name).getByRole('gridcell').nth(index).innerText();
}

test('Hub /tags: 初期のタグが見え、値が出て変わり、「再接続中…」が出ない', async ({
	page,
	baseURL
}) => {
	const traffic = recordTraffic(page, new URL(baseURL!).origin);
	await page.goto(TAGS_URL);
	await expect(page.getByText(BANNER)).toBeVisible();

	// 初期のデータ: 接続 2 本・グループ 2 つ（ツリー）、タグ（press・pump）。
	await expect(groupNode(page, 'press')).toBeVisible();
	await expect(groupNode(page, 'pump')).toBeVisible();
	await expect(page.getByText('再接続中…')).toHaveCount(0);

	await groupNode(page, 'press').click();
	await expect(page.getByRole('gridcell', { name: 'press_pressure', exact: true })).toBeVisible();
	await expect(page.getByRole('gridcell', { name: 'press_running', exact: true })).toBeVisible();
	await expect(page.getByRole('gridcell', { name: 'press_mode', exact: true })).toBeVisible();

	// 値: 数値（f32・小数 2 桁）が出て、しばらくすると変わる。
	await expect.poll(() => valueCellText(page, 'press_pressure')).toMatch(/^\s*\d+\.\d\d/);
	const first = await valueCellText(page, 'press_pressure');
	await expect
		.poll(() => valueCellText(page, 'press_pressure'), { timeout: 30_000 })
		.not.toBe(first);

	await expect(page.getByText('再接続中…')).toHaveCount(0);
	expect(traffic.forbidden()).toEqual([]);
	expect(traffic.unsupported).toEqual([]);
});

test('Hub /tags: 下のログのパネルの初回の取得が済み、「読み込めません」も警告も出ない', async ({
	page,
	baseURL
}) => {
	const traffic = recordTraffic(page, new URL(baseURL!).origin);
	// 取得は、パネルが画面に出てから（`setVisible`）始まる。デモの模擬は `window.fetch` の差し替えで
	// ネットワークを通らないので、`waitForResponse` は使えない。模擬の fetch を包んで完了を数える。
	// 模擬が差し替える前の getter は native の fetch をそのまま返す（模擬が `originalFetch` として
	// 控えるのを native にし、静的な資産の取得が計測を経て模擬へ戻る再帰を作らない。#1316 のレビュー）。
	await page.addInitScript(() => {
		const w = window as unknown as { __logFeedDone: number };
		w.__logFeedDone = 0;
		const native = window.fetch;
		let current: typeof fetch = native;
		Object.defineProperty(window, 'fetch', {
			configurable: true,
			get: () => current,
			set: (next: typeof fetch) => {
				current = async (input, init) => {
					const url =
						typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
					const response = await next(input, init);
					if (/\/api\/log-feed(\?|$)/.test(url)) w.__logFeedDone += 1;
					return response;
				};
			}
		});
	});
	await page.goto(TAGS_URL);
	await expect(page.getByText(BANNER)).toBeVisible();
	// 既定の配置では「ログ」は下に畳まれていて、見えるまで取得は始まらない（これが、前の E2E が
	// 拾えなかった本当の理由）。見出しを押して出す。
	await page.getByText('ログ', { exact: true }).last().click();
	await page.waitForFunction(
		() => (window as unknown as { __logFeedDone: number }).__logFeedDone >= 1
	);

	// 正常のときは状態の文言（`log-status`）自体が出ない。
	await expect(page.getByTestId('log-status')).toHaveCount(0);
	await expect(page.getByText('表示する記録はありません。')).toBeVisible();
	await expect(page.getByText('読み込めません')).toHaveCount(0);
	// 計測を挟んでも、同じオリジン・ベースパスの静的な資産は模擬を素通りして取れる（再帰しない）。
	const asset = await page.evaluate(async () => {
		const src = document.querySelector<HTMLLinkElement>('link[rel="modulepreload"]')?.href;
		if (!src) return { src: null, status: 0 };
		const response = await window.fetch(src);
		return { src, status: response.status };
	});
	expect(asset.src).not.toBeNull();
	expect(asset.status).toBe(200);
	expect(traffic.unsupported).toEqual([]);
	expect(traffic.forbidden()).toEqual([]);
});

test('Hub /tags: タグの追加・編集・削除が一覧に反映され、本物へは送らない', async ({
	page,
	baseURL
}) => {
	const traffic = recordTraffic(page, new URL(baseURL!).origin);
	await page.goto(TAGS_URL);
	await groupNode(page, 'pump').click();
	await expect(page.getByRole('gridcell', { name: 'pump_flow', exact: true })).toBeVisible();

	// 追加（保存して閉じる）。
	await page.getByRole('button', { name: 'タグを追加' }).click();
	const create = page.getByRole('complementary', { name: '新規作成' });
	await expect(create).toBeVisible();
	await create.getByLabel('名前').fill('demo_added');
	await create.getByLabel('アドレス').fill('40100');
	await create.getByLabel('データ型').selectOption({ value: 'u16' });
	await create.getByRole('button', { name: '保存して閉じる' }).click();
	await expect(page.getByText('作成しました')).toBeVisible();
	await expect(create).toBeHidden();
	// 画面の高さによっては追加した行が表示範囲（仮想化）の外なので、検索で絞ってから確かめる。
	const search = page.getByPlaceholder('外部名・名前・アドレスで検索');
	await search.fill('demo_added');
	const added = page.getByRole('gridcell', { name: 'demo_added', exact: true });
	await expect(added).toBeVisible();
	// 追加したタグにも値が出る（`config_changed` で catalog を引き直し、購読に入る）。
	// （アドレスは 40100 なので、値の列のセルだけを見る。）
	await expect.poll(() => valueCellText(page, 'demo_added')).toMatch(/\d/);

	// 編集（単位）。
	await added.click();
	const edit = page.getByRole('complementary', { name: 'demo_added を編集' });
	await expect(edit).toBeVisible();
	await edit.getByLabel('単位').fill('rpm');
	await edit.getByRole('button', { name: /^保存/ }).first().click();
	await expect(row(page, 'demo_added')).toContainText('rpm');

	// 削除（遅延実行: 確認の後、一覧からすぐ消える）。
	page.once('dialog', (dialog) => void dialog.accept());
	await edit.getByRole('button', { name: '削除' }).click();
	await expect(page.getByRole('gridcell', { name: 'demo_added', exact: true })).toHaveCount(0);

	// 取り消しの猶予（UNDO_WINDOW_MS）を過ぎて、遅延した DELETE が模擬に届いた後も消えたまま
	// （届いた DELETE が模擬の口で失敗すれば、一覧が戻るか失敗の表示が出る）。
	await page.waitForTimeout(UNDO_WINDOW_MS + 1500);
	await expect(page.getByRole('gridcell', { name: 'demo_added', exact: true })).toHaveCount(0);
	await expect(page.getByText('削除できません')).toHaveCount(0);

	// 初期のタグ（pump_flow）の単位も編集して残す。
	await search.fill('pump_flow');
	await expect(row(page, 'pump_flow')).toContainText('L/min');
	await page.getByRole('gridcell', { name: 'pump_flow', exact: true }).click();
	const editFlow = page.getByRole('complementary', { name: 'pump_flow を編集' });
	await expect(editFlow).toBeVisible();
	await editFlow.getByLabel('単位').fill('rpm');
	await editFlow.getByRole('button', { name: /^保存/ }).first().click();
	await expect(row(page, 'pump_flow')).toContainText('rpm');

	// 読み直すと、その編集は消えて初期のデータ（L/min）に戻る（保存しない）。
	await page.reload();
	await groupNode(page, 'pump').click();
	await expect(page.getByPlaceholder('外部名・名前・アドレスで検索')).toHaveValue('');
	await expect(page.getByRole('gridcell', { name: 'pump_flow', exact: true })).toBeVisible();
	await expect(row(page, 'pump_flow')).toContainText('L/min');
	await expect(row(page, 'pump_flow')).not.toContainText('rpm');
	await expect(page.getByRole('gridcell', { name: 'demo_added', exact: true })).toHaveCount(0);

	await page.waitForTimeout(1000);
	expect(traffic.forbidden()).toEqual([]);
	expect(traffic.unsupported).toEqual([]);
});

test('Hub /tags: 連続登録（アドレスの計算 `offset-addresses` の模擬）で数本のタグが作れる', async ({
	page,
	baseURL
}) => {
	const traffic = recordTraffic(page, new URL(baseURL!).origin);
	await page.goto(TAGS_URL);
	await groupNode(page, 'pump').click();
	await page.getByRole('button', { name: '連続登録' }).click();
	const pane = page.getByRole('complementary', { name: '連続登録' });
	await expect(pane).toBeVisible();
	await page.getByLabel('開始アドレス').fill('40200');
	await page.getByLabel('名前パターン').fill('demo_cont{n}');
	await page.getByLabel('開始番号').fill('1');
	await page.getByLabel('点数').fill('3');
	await expect(page.getByRole('heading', { level: 4, name: 'プレビュー（3件）' })).toBeVisible();
	const previewRows = page.locator('.preview-table tbody tr');
	await expect(previewRows).toHaveCount(3);
	await expect(previewRows.nth(2)).toContainText('demo_cont3');
	await expect(previewRows.nth(2)).toContainText('40202');
	await pane.getByRole('button', { name: '検証', exact: true }).click();
	await pane.getByRole('button', { name: '登録', exact: true }).click();
	// 画面の高さによっては追加した行が表示範囲（仮想化）の外なので、検索で絞ってから確かめる。
	await page.getByPlaceholder('外部名・名前・アドレスで検索').fill('demo_cont');
	for (const name of ['demo_cont1', 'demo_cont2', 'demo_cont3']) {
		await expect(page.getByRole('gridcell', { name, exact: true })).toBeVisible();
	}
	expect(traffic.forbidden()).toEqual([]);
	expect(traffic.unsupported).toEqual([]);
});

test('Hub /tags: 右ペインの「値を書き込む」欄が模擬の write-target を読み、書けない理由を出す（501 を出さない）', async ({
	page,
	baseURL
}) => {
	const traffic = recordTraffic(page, new URL(baseURL!).origin);
	await page.goto(TAGS_URL);
	await groupNode(page, 'pump').click();
	await page.getByRole('gridcell', { name: 'pump_flow', exact: true }).click();
	const flow = page.getByRole('complementary', { name: 'pump_flow を編集' });
	await expect(flow.getByRole('button', { name: '書き込む…' })).toBeVisible();

	// 読み取り専用の番地（Modbus の 3xxxx）のタグは、理由が出て、書き込みのボタンは無い。
	await page.getByRole('button', { name: 'タグを追加' }).click();
	const create = page.getByRole('complementary', { name: '新規作成' });
	await create.getByLabel('アドレス').fill('40100');
	await create.getByText('書き込み安全設定').click();
	const writeKind = create.locator('#tag-write-kind');
	await writeKind.selectOption('heartbeat');
	await create.getByLabel('アドレス').fill('30100');
	await expect(writeKind).toBeDisabled();
	await expect(writeKind).toHaveValue('normal');
	await expect(create.locator('.confirm-panel dd').last()).toHaveText(
		'不許可（番地が読み取り専用）'
	);
	await create.getByLabel('名前').fill('demo_ro');
	await create.getByRole('button', { name: '保存して閉じる' }).click();
	await page.getByPlaceholder('外部名・名前・アドレスで検索').fill('demo_ro');
	await page.getByRole('gridcell', { name: 'demo_ro', exact: true }).click();
	const pane = page.getByRole('complementary', { name: 'demo_ro を編集' });
	await expect(pane.getByTestId('tag-write-unavailable')).toHaveAttribute(
		'data-reason',
		'not_writable'
	);
	await expect(pane.getByRole('button', { name: '書き込む…' })).toHaveCount(0);
	expect(traffic.forbidden()).toEqual([]);
	expect(traffic.unsupported).toEqual([]);
});

test('Hub /tags: 生存信号のタグは、開いて保存しても種類が変わらず、書けない番地への変更は理由が出る', async ({
	page
}) => {
	await page.goto(TAGS_URL);
	await groupNode(page, 'pump').click();
	await page.getByRole('gridcell', { name: 'pump_flow', exact: true }).click();
	const pane = page.getByRole('complementary', { name: 'pump_flow を編集' });
	await pane.getByText('書き込み安全設定').click();
	const writeKind = pane.locator('#tag-write-kind');
	await writeKind.selectOption('heartbeat');
	await expect(pane.locator('.confirm-panel dd').last()).toHaveText('許可');
	await pane.getByRole('button', { name: '保存', exact: true }).click();
	await expect(page.getByText('更新しました')).toBeVisible();
	await expect(writeKind).toHaveValue('heartbeat');

	await pane.getByLabel('アドレス').fill('30001');
	await pane.getByRole('button', { name: '保存', exact: true }).click();
	await expect(pane.getByText('書き込めなくなるため、保存できません')).toBeVisible();
	await expect(writeKind).toHaveValue('heartbeat');
});

test('Hub /tags: 書けないタグの複製・オフセットコピーは、書けるようになることを追加の前に示す', async ({
	page,
	baseURL
}) => {
	const traffic = recordTraffic(page, new URL(baseURL!).origin);
	// 模擬の fetch を包んで、タグを作る本文を控える（模擬はネットワークを通らない）。
	await page.addInitScript(() => {
		const w = window as unknown as { __tagPosts: string[] };
		w.__tagPosts = [];
		const native = window.fetch;
		let current: typeof fetch = native;
		Object.defineProperty(window, 'fetch', {
			configurable: true,
			get: () => current,
			set: (next: typeof fetch) => {
				current = (input, init) => {
					const url =
						typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
					if (init?.method === 'POST' && /\/api\/tags(\/batch)?$/.test(url))
						w.__tagPosts.push(String(init.body));
					return next(input, init);
				};
			}
		});
	});
	await page.goto(TAGS_URL);
	await groupNode(page, 'pump').click();
	await expect(page.getByRole('gridcell', { name: 'pump_flow', exact: true })).toBeVisible();
	// 書けない元は、読み取り専用の番地に置く（本文の形は画面の追加と同じ）。
	const status = await page.evaluate(async () => {
		const tags: { name: string; collectionGroupId: number }[] = await (
			await window.fetch('/api/tags')
		).json();
		const response = await window.fetch('/api/tags', {
			method: 'POST',
			headers: { 'Content-Type': 'application/json' },
			body: JSON.stringify({
				name: 'demo_readonly',
				collectionGroupId: tags.find((t) => t.name === 'pump_flow')!.collectionGroupId,
				address: '30300',
				dataType: 'u16',
				decimals: 0,
				enabled: true
			})
		});
		(window as unknown as { __tagPosts: string[] }).__tagPosts.length = 0;
		return response.status;
	});
	expect(status).toBe(201);
	const search = page.getByPlaceholder('外部名・名前・アドレスで検索');
	await search.fill('demo_readonly');
	const readOnly = page.getByRole('gridcell', { name: 'demo_readonly', exact: true });

	// オフセットコピーは同じ領域に写るので、写しも書けない（注意は出ない）。
	await page.getByTestId('tag-selection-mode-toggle').click();
	await readOnly.click();
	await page.getByTestId('tag-bulk-offset-copy-open').click();
	await page.getByTestId('tag-bulk-offset-copy-words').fill('10');
	await expect(
		page.locator('[data-testid="tag-bulk-offset-copy-preview-table"] tbody tr')
	).toContainText('30');
	await expect(page.getByTestId('tag-bulk-offset-copy-becomes-writable')).toHaveCount(0);
	await page.getByTestId('tag-selection-mode-toggle').click();

	// 単体の複製。書ける番地を入れると出て、読み取り専用の番地では消える。
	await readOnly.click();
	await page.getByTestId('tag-duplicate-button').click();
	const create = page.getByRole('complementary', { name: '新規作成' });
	const note = create.getByTestId('tag-duplicate-becomes-writable');
	await expect(create.getByRole('heading', { name: '複製元との差分' })).toBeVisible();
	await expect(note).toHaveCount(0);
	await create.getByLabel('アドレス').fill('40310');
	await expect(note).toBeVisible();
	await create.getByLabel('アドレス').fill('30310');
	await expect(note).toHaveCount(0);
	await create.getByLabel('アドレス').fill('40310');
	await expect(note).toBeVisible();
	await create.getByRole('button', { name: '保存して閉じる' }).click();
	await expect(create).toBeHidden();

	const result = await page.evaluate(async () => ({
		posts: (window as unknown as { __tagPosts: string[] }).__tagPosts,
		tags: (await (await window.fetch('/api/tags')).json()) as {
			name: string;
			address: string;
			writable: boolean;
		}[]
	}));
	// 番地の入力の後に走る検査だけの送信（dryRun）は、間に合えば混ざる。
	for (const post of result.posts) expect(post).not.toContain('writable');
	expect(result.posts.filter((post) => JSON.parse(post).dryRun !== true)).toHaveLength(1);
	expect(result.tags.find((t) => t.name === 'demo_readonly_copy')).toMatchObject({
		address: '40310',
		writable: true
	});
	expect(result.tags.find((t) => t.name === 'demo_readonly')).toMatchObject({
		address: '30300',
		writable: false
	});
	expect(traffic.forbidden()).toEqual([]);
	expect(traffic.unsupported).toEqual([]);
});
