/**
 * DB 連携の受付の状態の見せ方と、定義の「無人の送り直し」（#1710）。
 * 共有の Hub の受付状態を変えないよう、DB 連携の管理 API はすべて差し替える。
 */
import { expect, test, type Page } from '@playwright/test';
import { ensureLoggedIn } from './banto-hub-auth';

const at = '2026-12-28 00:00:00';

const idle = {
	enabled: false,
	autoResume: false,
	stopUnsaved: false,
	resumesAfterRecovery: false,
	inFlight: 0,
	pending: 0,
	unresolved: 0,
	auditFailed: false,
	lastAuditFailureAt: null as string | null,
	slots: [],
	investigations: [],
	recent: [] as unknown[],
	unknownReplies: [] as unknown[],
	retention: []
};

/** 横にはみ出していないこと。表は自分の `.scroll` の中で横に送る。 */
async function expectNoOverflow(page: Page) {
	for (const width of [1280, 1024, 360]) {
		await page.setViewportSize({ width, height: 900 });
		expect(
			await page.locator('.db').evaluate((el) => el.scrollWidth - el.clientWidth),
			`width ${width}`
		).toBeLessThanOrEqual(0);
	}
	await page.setViewportSize({ width: 1280, height: 900 });
}

test('DB 登録受付の状態と停止・再開・応答喪失の報告の知らせ', async ({ page }) => {
	await page.goto('/login');
	await ensureLoggedIn(page);
	let status = { ...idle, enabled: true };
	let unreachable = false;
	const puts: unknown[] = [];
	await page.route('**/api/db-resources**', (route) => route.fulfill({ json: [] }));
	await page.route('**/api/db-keys**', (route) => route.fulfill({ json: [] }));
	await page.route('**/api/db-command-*', async (route) => {
		const req = route.request();
		if (unreachable) return route.abort();
		if (req.method() === 'PUT') {
			const body = req.postDataJSON();
			puts.push(body);
			status = {
				...idle,
				enabled: body.enabled,
				autoResume: body.autoResume ?? false
			};
		} else if (req.method() === 'POST') {
			// 保存の失敗。受付は止まり、停止はまだ保存できていない。
			status = { ...idle, stopUnsaved: true, auditFailed: true };
			return route.fulfill({
				status: 500,
				json: { error: 'storage', message: '管理情報を読み書きできませんでした' }
			});
		}
		return route.fulfill({ json: status });
	});
	await page.goto('/db-resources');
	const button = (name: string) => page.getByRole('button', { name, exact: true });
	const show = async (next: Partial<typeof idle>) => {
		status = { ...idle, ...next };
		await button('受付状態を更新').click();
	};
	await expect(page.getByText('DB 登録受付 ・ 受付中')).toBeVisible();
	await expect(page.getByText(/受付を自動で戻す設定 ・ しない/)).toBeVisible();

	unreachable = true;
	await button('受付状態を更新').click();
	await expect(page.getByText('DB 登録受付 ・ 確認できません')).toBeVisible();
	await expect(
		page.getByRole('alert').filter({ hasText: '停止済みとみなして Hub を再起動しないでください' })
	).toBeVisible();
	await expect(page.getByText('DB 登録受付 ・ 停止中')).toHaveCount(0);
	await expect(button('DB 登録受付を停止')).toBeVisible();
	await expectNoOverflow(page);
	unreachable = false;

	await show({ stopUnsaved: true });
	await expect(
		page.getByRole('alert').filter({ hasText: '停止を保存できていません' })
	).toBeVisible();
	await expect(button('停止を保存し直す')).toBeVisible();
	await expectNoOverflow(page);

	await show({ autoResume: true, resumesAfterRecovery: true, auditFailed: true });
	await expect(page.getByText(/自動で受付を戻します/)).toBeVisible();
	await expect(button('停止を維持し、自動で戻さない')).toBeVisible();
	await expectNoOverflow(page);

	// 起動時の監査の失敗の後。
	await show({
		autoResume: true,
		unknownReplies: [{ resourceId: 3, count: 2, lastAt: at }],
		recent: [
			{
				id: 1,
				at,
				correlationId: 'run-1',
				result: 'duplicate',
				reason: null,
				content: 'mismatch',
				unknownReply: true,
				resourceId: 3,
				contractVersion: 'batch-v1'
			}
		]
	});
	await expect(page.getByText(/次に Hub を起動すると受付が戻ります/)).toBeVisible();
	await expect(page.getByText('#3（一覧にない定義） ・ 2 件')).toBeVisible();
	await page.getByText('直近の登録結果と監査の保持状況').click();
	await expect(page.getByRole('row').filter({ hasText: 'run-1' })).toContainText(
		'重複 ・ 中身は相違 ・ 応答は結果不明'
	);
	await expectNoOverflow(page);
	await button('停止を維持し、自動で戻さない').click();
	await expect(page.getByText('管理者が再開するまで停止したままです。')).toBeVisible();

	await page.getByText('DB 登録受付の再開条件を確認').click();
	const auto = page.getByLabel('Hub の再起動と監査の障害の後に、受付を自動で戻す');
	await expect(auto).not.toBeChecked();
	await page.getByLabel(/切断した接続を含め/).check();
	await page.getByLabel(/元の要求が再実行されない/).check();
	await auto.check();
	page.once('dialog', (dialog) => {
		expect(dialog.message()).toContain('受付を自動で戻します');
		void dialog.accept();
	});
	await button('DB 登録受付を再開').click();
	await expect(page.getByText(/受付を自動で戻す設定 ・ する/)).toBeVisible();
	expect(puts).toEqual([
		{ enabled: false },
		{ enabled: true, transactionsEnded: true, replayPrevented: true, autoResume: true }
	]);

	await page.getByText('送信元での応答喪失を報告').click();
	await page.getByLabel('送信元 ID').fill('line_A');
	await page.getByLabel('相関 ID', { exact: true }).fill('run-1');
	page.once('dialog', (dialog) => dialog.accept());
	await button('調査を登録').click();
	const failure = page.getByRole('alert').filter({ hasText: '調査は登録できていません' });
	await expect(failure).toBeVisible();
	await expectNoOverflow(page);
	// 停止だけが後で保存されて警告が消えても、報告の失敗は残る。
	await show({});
	await expect(page.getByText('停止を保存できていません')).toHaveCount(0);
	await expect(failure).toBeVisible();
	await expect(page.getByLabel('送信元 ID')).toHaveValue('line_A');
	await button('報告の失敗の知らせを閉じる').click();
	await expect(failure).toHaveCount(0);
});

test('無人の送り直しを認めるバッチ登録を保存し、一覧で分かる', async ({ page }) => {
	await page.goto('/login');
	await ensureLoggedIn(page);
	await page.route('**/api/db-command-*', (route) => route.fulfill({ json: idle }));
	await page.route('**/api/db-keys**', (route) => route.fulfill({ json: [] }));
	await page.route('**/api/plc-connections', (route) =>
		route.fulfill({
			json: [
				{
					id: 9,
					name: '試験用PG',
					enabled: true,
					protocol: 'postgres',
					simulation: false,
					settings: {}
				}
			]
		})
	);
	const saved: { definition: { resend?: string } }[] = [];
	const row = {
		id: 41,
		name: 'batch',
		kind: 'command',
		generation: 1,
		draftVersion: 1,
		validated: false,
		activeVersion: null,
		activeConnectionId: null,
		contractVersion: null,
		draft: null as unknown
	};
	await page.route('**/api/db-resources**', (route) => {
		const req = route.request();
		if (req.method() !== 'GET') {
			const body = req.postDataJSON();
			saved.push(body);
			row.draft = body.definition;
			return route.fulfill({ json: row });
		}
		return route.fulfill({ json: row.draft ? [row] : [] });
	});
	await page.goto('/db-resources');
	const click = (name: string) => page.getByRole('button', { name, exact: true }).click();
	await click('バッチ登録を追加');
	const resend = page.getByRole('combobox', { name: '無人の送り直し' });
	await expect(resend).toHaveValue('false');
	await resend.selectOption({ label: '認める' });
	await page.getByLabel('定義の外部名').fill('batch');
	await page.getByLabel('PostgreSQL 接続').selectOption({ label: '試験用PG' });
	await page.getByRole('textbox', { name: '表', exact: true }).fill('results');
	await page.getByLabel('固定の記録名').fill('line');
	await page.getByLabel('記録名とバッチ識別子の一意制約名').fill('results_key');
	await page.getByLabel('列の外部名').last().fill('rpm');
	await page.getByLabel('DB 列名').last().fill('rpm');
	await expectNoOverflow(page);
	page.once('dialog', (dialog) => dialog.accept());
	await click('下書きを保存');
	await expect(page.getByText('下書き ・ 無人の送り直しを認める')).toBeVisible();
	expect(saved[0].definition.resend).toBe('automatic');
	await click('編集');
	await expect(resend).toHaveValue('true');
	await resend.selectOption({ label: '認めない（既定）' });
	await click('下書きを保存');
	await expect(page.getByText('下書き ・ 無人の送り直しを認める')).toHaveCount(0);
	expect(saved[1].definition).not.toHaveProperty('resend');
});
