import { expect, test } from '@playwright/test';

const target = { reportId: 7, kind: 'daily', period: '2025-04-01' };
const fromMs = Date.parse('2025-04-01T00:00:00+09:00');
const toMs = fromMs + 3600000;
const row = {
	...target,
	name: '保存した日報',
	revision: 2,
	definitionRevision: 3,
	createdAtMs: toMs,
	changedAtMs: toMs + 500,
	missing: true,
	automatic: false,
	xlsxPath: null,
	xlsxError: null,
	message: null
};
const firstPath = 'reports/daily/2025/保存した日報_id7_20250401.xlsx';
const collision = '同じ名前のファイルがあります。';
function table(name: string) {
	return {
		reportId: 7,
		name,
		title: '',
		revision: 3,
		date: target.period,
		fromMs,
		toMs,
		utcOffsetMs: 32400000,
		stampLabels: [],
		rows: [{ localHour: 0, startMs: fromMs, endMs: toMs }],
		notes: [],
		pages: [
			{
				heading: name + 'の集計',
				items: [
					{
						tagId: 42,
						heading: '温度',
						unit: null,
						decimals: 1,
						aggregation: 'average',
						cells: [{ value: 24.1, state: 'ok', validMs: 3600000 }],
						tail: { max: null, min: null, avg: null, sum: null }
					}
				]
			}
		]
	};
}
test.beforeEach(async ({ page }) => {
	await page.goto('/login');
	await page.getByLabel('ユーザー名').fill('e2e-admin');
	await page.getByLabel('パスワード').fill('E2eAdminPass1');
	await page.getByRole('button', { name: 'ログイン' }).click();
	await expect(page).toHaveURL(/\/monitor$/);
	await page.route('**/api/trend-notes/query', (route) =>
		route.fulfill({ json: { notes: [], more: false, canCreate: false } })
	);
	await page.route(/\/api\/report-finals\/7\/daily\/2025-04-01\/[12]$/, (route) => {
		const revision = Number(route.request().url().slice(-1));
		const name = '保存時' + revision;
		return route.fulfill({
			json: {
				row: {
					...row,
					revision,
					xlsxPath: revision === 1 ? firstPath : null,
					xlsxError: revision === 2 ? collision : null
				},
				definition: { name, title: '', stampLabels: ['確認'] },
				table: table(name),
				changes: ['元の世代が変わりました'],
				reason: '定期点検'
			}
		});
	});
});

test('共通認証参加版では自動印刷の制限理由を案内し、設定を取得しない', async ({ page }) => {
	await page.route('**/api/auth/status', async (route) => {
		const response = await route.fetch();
		await route.fulfill({
			response,
			json: { ...(await response.json()), userManagement: { name: 'Hub' } }
		});
	});
	let requests = 0;
	await page.route('**/api/report-print', (route) => {
		requests++;
		return route.abort();
	});
	await page.goto('/reports');
	await expect(page.getByText(/印刷補助に必要なローカルログイン/)).toBeVisible();
	await expect(page.getByText('自動印刷の設定と履歴')).toHaveCount(0);
	expect(requests).toBe(0);
});

test('帳票ごとに印刷先を設定・変更・解除し、失敗と結果未確認を区別する', async ({ page }) => {
	const report = { id: 7, name: row.name, kind: target.kind, enabled: true, itemCount: 1 };
	let printer: string | null = null;
	const changes: (string | null)[] = [];
	await page.route('**/api/reports', (route) => route.fulfill({ json: [report] }));
	await page.route('**/api/report-print', (route) =>
		route.fulfill({
			json: {
				settings: printer ? [{ reportId: 7, printer }] : [],
				jobs: ['failed', 'processing', 'submitted'].map((state, id) => ({
					...target,
					id,
					state,
					revision: 1,
					printer: '事務所',
					updatedAtMs: toMs
				}))
			}
		})
	);
	await page.route('**/api/report-print/7', (route) => {
		expect(route.request().method()).toBe('PUT');
		printer = route.request().postDataJSON().printer;
		changes.push(printer);
		return route.fulfill({ contentType: 'application/json', body: 'null' });
	});
	page.on('dialog', (dialog) => dialog.accept());
	await page.goto('/reports');
	await page.getByText('自動印刷の設定と履歴').click();
	await expect(page.getByText('失敗・要確認', { exact: true })).toBeVisible();
	await expect(page.getByText('処理中・結果未確認', { exact: true })).toBeVisible();
	await expect(page.getByText('送信済み', { exact: true })).toBeVisible();
	const input = page.getByLabel('保存した日報 のプリンター名');
	await input.fill('事務所');
	await page.getByRole('button', { name: '自動印刷を有効化' }).click();
	await expect(page.getByText(/有効 事務所/)).toBeVisible();
	await input.fill('現場');
	await page.getByRole('button', { name: '印刷先を変更' }).click();
	await expect(page.getByText(/有効 現場/)).toBeVisible();
	await page.getByRole('button', { name: '自動印刷を無効化' }).click();
	await expect(page.getByRole('button', { name: '自動印刷を有効化' })).toBeVisible();
	expect(changes).toEqual(['事務所', '現場', null]);
});

test('記録なしの確認と理由の両方が揃ってから手動で完成する', async ({ page }) => {
	await page.route('**/api/reports/7/daily?*', (route) => route.fulfill({ json: table('現在') }));
	await page.route('**/api/report-finals/7/daily/2025-04-01/status', (route) =>
		route.fulfill({
			json: {
				definitionRevision: 3,
				revision: 0,
				canComplete: true,
				confirmationId: 'confirmed',
				missingFields: ['1ページ 1列目 温度：5時（6行目）'],
				missing: true,
				message: '記録なしがあります'
			}
		})
	);
	await page.route('**/api/report-finals', (route) =>
		route.fulfill({ json: { ...row, revision: 1 } })
	);
	await page.goto('/reports/daily?id=7&date=2025-04-01');
	await page.getByRole('button', { name: '完成状況を確認' }).click();
	const submit = page.getByTestId('report-final-submit');
	await expect(page.getByLabel('記録なしの欄', { exact: true })).toContainText('温度：5時');
	await expect(submit).toHaveText('このまま完成');
	await expect(submit).toBeDisabled();
	await page.getByLabel('完成の理由').fill('定期点検');
	await expect(submit).toBeDisabled();
	await page.getByLabel('記録なしの欄を含めて完成することを確認しました').check();
	await page.route(
		'**/api/report-finals',
		(route) =>
			route.fulfill({
				status: 409,
				json: {
					kind: 'validation',
					field_errors: [{ field: 'expectedRevision', message: '確認後に集計結果が変わりました。' }]
				}
			}),
		{ times: 1 }
	);
	await submit.click();
	await expect(page.getByTestId('report-final-status')).toContainText(
		'確認後に集計結果が変わりました。'
	);
	await expect(submit).toHaveCount(0);
	await page.getByRole('button', { name: '完成状況を確認' }).click();
	const ack = page.getByLabel('記録なしの欄を含めて完成することを確認しました');
	await expect(ack).not.toBeChecked();
	await page.getByLabel('完成の理由').fill('定期点検');
	await expect(submit).toBeDisabled();
	await ack.check();
	const post = page.waitForRequest(
		(req) => req.method() === 'POST' && req.url().endsWith('/api/report-finals')
	);
	await page.route(
		'**/api/report-finals/7/daily/2025-04-01/1',
		(route) =>
			route.fulfill({
				json: {
					row: { ...row, revision: 1 },
					definition: { name: '保存時1', title: '', stampLabels: [] },
					table: table('保存時1'),
					changes: [],
					reason: '定期点検'
				}
			}),
		{ times: 1 }
	);
	await submit.click();
	expect((await post).postDataJSON()).toEqual({
		...target,
		expectedRevision: 0,
		expectedDefinitionRevision: 3,
		acceptMissing: true,
		confirmationId: 'confirmed',
		reason: '定期点検'
	});
	const detail = page.getByTestId('report-final-detail');
	await expect(detail).toContainText('保存時1の集計');
	await expect(detail).toContainText('Excel 出力待ち');
	await detail.getByRole('button', { name: 'この版を再読み込み' }).click();
	await expect(detail).toContainText(firstPath);
	await expect(submit).toHaveCount(0);
});

test('定義の削除後も完成版の旧版と元の変更理由を読める', async ({ page }) => {
	await page.route('**/api/reports', (route) => route.fulfill({ json: [] }));
	await page.route('**/api/report-finals?*', (route) =>
		route.fulfill({
			json: [
				{ ...row, xlsxError: collision },
				{ ...row, revision: 0, reportId: 9, changedAtMs: null, message: '締めを確認してください' }
			]
		})
	);
	await page.goto('/reports');
	await page.getByRole('link', { name: '完成版と未完成の一覧' }).click();
	const list = page.getByTestId('report-final-list');
	await expect(list).toContainText('締めを確認してください');
	await expect(list).toContainText('元のデータが変わりました');
	await expect(list.getByRole('row').filter({ hasText: '未完成' })).toContainText('対象外');
	await expect(list.getByRole('row').filter({ hasText: '第2版' })).toContainText(collision);
	await expect(list.getByRole('link', { name: '途中経過を見る' })).toHaveCount(0);
	await list.getByRole('button', { name: '開く' }).click();
	const detail = page.getByTestId('report-final-detail');
	await expect(detail).toContainText('保存時2の集計');
	await expect(detail).toContainText('元の世代が変わりました');
	await expect(detail).toContainText(collision);
	await detail.getByRole('button', { name: '前の版' }).click();
	await expect(detail).toContainText('保存時1の集計');
	await expect(detail).not.toContainText('保存時2の集計');
	await expect(detail).toContainText('Excel 出力済み');
	await expect(detail).toContainText(firstPath);
	await expect(detail).not.toContainText(collision);
});
