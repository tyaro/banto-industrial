/**
 * #1280 PR2（docs/hub/hub-manual-write-design.md §7）: `/tags` の右（属性）ペインの
 * 「値を書き込む」欄と、確認のモーダル・結果・`/write-audit?tagId=` の実 DOM 受け入れ。
 *
 * 1. 書き込み不可のタグは、欄に理由が出てボタンが無い。
 * 2. 書き込めるタグ（シミュレーション接続）は、入力 → 「書き込む…」→ 確認のモーダル
 *    （送り先はシミュレータの帯）→ 「書き込む」で ok。監査 ID と、管理者への「履歴を見る」が出て、
 *    `/write-audit?tagId=` が口「管理画面」の行をそのタグだけで見せる。書き込み監査と
 *    一般監査で、利用者 UID を完全一致で絞り込み、同じ人の記録を確認できる。
 * 3. 確認のモーダルを開いたまま、背後で同じタグの番地を API で変えると、モーダルの
 *    「書き込む」は 409 `write_target_changed` になり、何も書かずに「確認からやり直し」を
 *    出す（読み直した新しい書き込み先でもう一度押せば ok）。
 *
 * 前提データは `page.request` で REST を直接叩いて作る（`banto-hub-tags-edit-pane.spec.ts`
 * と同じパターン）。ファイル名は `banto-hub-smoke.spec.ts` より辞書順で後。
 */
import { expect, test, type Page } from '@playwright/test';
import {
	CSRF_HEADERS,
	fetchAuthToken,
	groupNodeByName,
	HUB_ADMIN_USERNAME,
	injectAuthToken
} from './banto-hub-auth';

const CONNECTION_NAME = 'e2e-mwrite-plc';
const GROUP_NAME = 'e2e-mwrite-group';
const TAG_W = 'e2e-mwrite-writable';
const TAG_R = 'e2e-mwrite-readonly';

test.describe.serial('banto-hub 管理画面からの手動書き込み (#1280 PR2)', () => {
	let page: Page;
	let token: string;
	let tagWId = 0;
	let startedCollection = false;

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage();
		await page.goto('/login');
		token = await fetchAuthToken(page.request);
		await injectAuthToken(page, token);
		const headers = { ...CSRF_HEADERS, Authorization: `Bearer ${token}` };

		const connectionRes = await page.request.post('/api/plc-connections', {
			headers,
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
			headers,
			data: { name: GROUP_NAME, plcConnectionId: connection.id, periodMs: 1000, enabled: true }
		});
		expect(groupRes.ok()).toBe(true);
		const group = (await groupRes.json()) as { id: number };
		for (const [name, address, writable] of [
			[TAG_W, '40101', true],
			[TAG_R, '40102', false]
		] as const) {
			const tagRes = await page.request.post('/api/tags', {
				headers,
				data: {
					name,
					collectionGroupId: group.id,
					address,
					dataType: 'u16',
					decimals: 0,
					enabled: true,
					writable,
					tagKind: 'plc'
				}
			});
			expect(tagRes.ok()).toBe(true);
			if (name === TAG_W) tagWId = ((await tagRes.json()) as { id: number }).id;
		}

		// 書き込みは収集が動いている間だけ通る（）。全接続がシミュレーション
		// なので、全体を模擬で始める。
		const startRes = await page.request.post('/api/collection/start-all-simulation', { headers });
		expect(startRes.ok(), await startRes.text()).toBe(true);
		startedCollection = true;
	});

	test.afterAll(async () => {
		if (startedCollection) {
			await page.request.post('/api/collection/stop', {
				headers: { ...CSRF_HEADERS, Authorization: `Bearer ${token}` }
			});
		}
		await page.close();
	});

	async function selectTag(name: string): Promise<void> {
		await page.goto('/tags');
		await groupNodeByName(page, GROUP_NAME).click();
		await page.getByRole('gridcell', { name, exact: true }).click();
		await expect(page.getByRole('complementary', { name: `${name} を編集` })).toBeVisible();
	}

	test('1. 書き込み不可のタグは理由が出て、書き込みのボタンが無い', async () => {
		await selectTag(TAG_R);
		const panel = page.getByTestId('tag-write-panel');
		await expect(panel.getByTestId('tag-write-unavailable')).toHaveAttribute(
			'data-reason',
			'not_writable'
		);
		await expect(panel.getByTestId('tag-write-unavailable')).toContainText('書き込み不可');
		await expect(panel.getByRole('button', { name: '書き込む…' })).toHaveCount(0);
		await expect(panel.getByTestId('tag-write-input')).toHaveCount(0);
	});

	test('2. シミュレーション接続のタグへ、入力 → 確認 → 書き込みで ok・監査の行が付く', async () => {
		await selectTag(TAG_W);
		const panel = page.getByTestId('tag-write-panel');
		await expect(panel.getByTestId('tag-write-destination')).toHaveAttribute(
			'data-destination',
			'simulator'
		);
		const input = panel.getByTestId('tag-write-input');
		await input.fill('123');
		// 入力しただけ・Enter では送らず、確認のモーダルも開かない。
		await input.press('Enter');
		await expect(page.getByTestId('tag-write-confirm')).toHaveCount(0);
		await expect(panel.getByTestId('tag-write-result')).toHaveCount(0);

		await panel.getByRole('button', { name: '書き込む…' }).click();
		const confirm = page.getByTestId('tag-write-confirm');
		await expect(confirm).toBeVisible();
		await expect(confirm.getByTestId('tag-write-confirm-tag')).toContainText(TAG_W);
		await expect(confirm.getByTestId('tag-write-confirm-destination')).toContainText(
			'シミュレータ'
		);
		await expect(confirm.getByTestId('tag-write-confirm-values')).toContainText('123');
		await expect(confirm.getByTestId('tag-write-confirm-settings')).toContainText('unit_id: 1');
		await confirm.getByTestId('tag-write-confirm-send').click();

		const result = panel.getByTestId('tag-write-result');
		await expect(result).toHaveAttribute('data-kind', 'ok');
		await expect(result).toContainText('書き込みました');
		await expect(result.getByTestId('tag-write-audit-id')).toBeVisible();

		// 管理者には「履歴を見る」が出る。タグで絞った監査の一覧に口「管理画面」の行がある。
		await result.getByTestId('tag-write-history-link').click();
		await expect(page).toHaveURL(new RegExp(`/write-audit\\?tagId=${tagWId}$`));
		await expect(page.getByTestId('write-audit-tag-filter')).toContainText(`${tagWId}`);
		const row = page.getByRole('row').filter({ hasText: TAG_W }).first();
		await expect(row.getByTestId('write-audit-channel')).toHaveText('管理画面');
		await expect(row.getByTestId('write-audit-operator')).not.toHaveText('—');
		await expect(row).toContainText('成功');

		// 名前ではなく、ログインしたアカウント自身の UID を両方の詳細で確かめる。
		const response = await page.request.get('/api/auth/identity', {
			headers: { ...CSRF_HEADERS, Authorization: `Bearer ${token}` }
		});
		expect(response.ok()).toBe(true);
		const { accountId: uid } = (await response.json()) as { accountId: string };
		expect(uid).toMatch(/^.{2,}$/);
		const detail = page.getByTestId('audit-actor-uid');
		await row.click();
		await expect(detail).toHaveText(uid);

		const uidInput = page.getByLabel('利用者 UID（完全一致）');
		const apply = page.getByRole('button', { name: 'UID で絞り込む' });
		const clear = page.getByRole('button', { name: 'UID を解除' });
		await uidInput.fill(uid.slice(0, -1));
		await apply.click();
		await expect(page.getByText('書き込み監査の記録はありません。')).toBeVisible();
		await expect(detail).toHaveCount(0);
		await uidInput.fill(uid);
		await apply.click();
		await expect(row).toBeVisible();
		await clear.click();
		await expect(uidInput).toHaveValue('');
		await expect(page.getByTestId('write-audit-tag-filter')).toContainText(`${tagWId}`);
		await expect(row).toBeVisible();

		await page.goto('/audit-log');
		await uidInput.fill(uid.slice(0, -1));
		await apply.click();
		await expect(page.getByText(/^0件の記録があります。/)).toBeVisible();
		await uidInput.fill(uid);
		await apply.click();
		await page.getByRole('row').filter({ hasText: HUB_ADMIN_USERNAME }).first().click();
		await expect(detail).toHaveText(uid);
		await clear.click();
		await expect(uidInput).toHaveValue('');
		await expect(detail).toHaveCount(0);
		await expect(page.getByText(/^[1-9][\d,]*件の記録があります。/)).toBeVisible();
	});

	test('3. 確認の後で書き込み先が変わると、書かずに確認からやり直しを求める', async () => {
		await selectTag(TAG_W);
		const panel = page.getByTestId('tag-write-panel');
		await panel.getByTestId('tag-write-input').fill('5');
		await panel.getByRole('button', { name: '書き込む…' }).click();
		const confirm = page.getByTestId('tag-write-confirm');
		await expect(confirm).toBeVisible();

		// モーダルを開いたまま、背後で同じタグの番地を変える（確認した書き込み先がずれる）。
		// 収集中の変更は pending に積まれる（202）ので、適用して DB と catalog に反映する。
		const headers = { ...CSRF_HEADERS, Authorization: `Bearer ${token}` };
		const current = (await (await page.request.get(`/api/tags/${tagWId}`, { headers })).json()) as {
			revision: number;
			collectionGroupId: number;
		};
		const queued = await page.request.put(`/api/tags/${tagWId}`, {
			headers,
			data: {
				name: TAG_W,
				collectionGroupId: current.collectionGroupId,
				address: '40103',
				dataType: 'u16',
				decimals: 0,
				enabled: true,
				writable: true,
				tagKind: 'plc',
				revision: current.revision
			}
		});
		expect(queued.status(), await queued.text()).toBe(202);
		const pendingId = ((await queued.json()) as { pending: { id: number } }).pending.id;
		const applied = await page.request.post(`/api/pending-changes/${pendingId}/apply`, {
			headers
		});
		expect(applied.ok(), await applied.text()).toBe(true);

		const [response] = await Promise.all([
			page.waitForResponse((r) => r.url().endsWith(`/api/tags/${tagWId}/write`)),
			confirm.getByTestId('tag-write-confirm-send').click()
		]);
		expect(response.status()).toBe(409);
		expect(((await response.json()) as { error: string }).error).toBe('write_target_changed');
		// 何も送らず、モーダルは開いたまま「確認からやり直し」を出す。結果の欄は ok にならない。
		await expect(confirm.getByTestId('tag-write-confirm-notice')).toContainText(
			'書き込み先の設定が変わりました'
		);
		await expect(panel.getByTestId('tag-write-result')).toHaveCount(0);

		// 読み直した新しい書き込み先で、もう一度押せば書ける。
		const [second] = await Promise.all([
			page.waitForResponse((r) => r.url().endsWith(`/api/tags/${tagWId}/write`)),
			confirm.getByTestId('tag-write-confirm-send').click()
		]);
		expect(second.status()).toBe(200);
		await expect(panel.getByTestId('tag-write-result')).toHaveAttribute('data-kind', 'ok');
	});
	test('4. 送信中に画面幅が変わっても、結果（結果不明・監査 ID）が失われない', async () => {
		await selectTag(TAG_W);
		const panel = page.getByTestId('tag-write-panel');
		await panel.getByTestId('tag-write-input').fill('55');
		await panel.getByRole('button', { name: '書き込む…' }).click();
		const confirm = page.getByTestId('tag-write-confirm');
		await expect(confirm).toBeVisible();

		// 装置には触れない: POST の応答を止めておく。
		let release: (() => void) | undefined;
		const held = new Promise<void>((resolve) => (release = resolve));
		let posted = false;
		await page.route('**/api/tags/*/write', async (route) => {
			if (route.request().method() !== 'POST') return route.fallback();
			posted = true;
			await held;
			await route.fulfill({
				status: 502,
				contentType: 'application/json',
				body: JSON.stringify({ error: 'write_uncertain', tagId: tagWId, auditId: 999 })
			});
		});
		try {
			await confirm.getByTestId('tag-write-confirm-send').click();
			await expect.poll(() => posted).toBe(true);

			// 送信中に狭い幅へ。右ペインのパネルは壊れ、ドロワーのパネルが作られる。
			await page.setViewportSize({ width: 880, height: 800 });
			const drawer = page.getByRole('dialog', { name: `${TAG_W} を編集` });
			await expect(drawer).toBeVisible();
			const drawerPanel = drawer.getByTestId('tag-write-panel');
			// 送信中は二重に書き込めない。
			await expect(drawerPanel.getByTestId('tag-write-open')).toBeDisabled();

			release?.();
			const result = drawerPanel.getByTestId('tag-write-result');
			await expect(result).toHaveAttribute('data-kind', 'uncertain');
			await expect(result.getByTestId('tag-write-uncertain-caution')).toBeVisible();
			await expect(result.getByTestId('tag-write-audit-id')).toContainText('999');
		} finally {
			release?.();
			await page.unroute('**/api/tags/*/write');
			await page.setViewportSize({ width: 1280, height: 720 });
		}
	});
});
