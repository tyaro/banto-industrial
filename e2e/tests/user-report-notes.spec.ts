/**
 * #1323 画面と印刷のメモ。smoke.spec.ts の管理者でログインし、帳票の応答だけを
 * 決め打ちして端末の時差や現在のタグ設定に依存せず、脚注の照会範囲と表示を確かめる。
 */
import { expect, test } from '@playwright/test';

test.beforeEach(async ({ page }) => {
	await page.goto('/login');
	await page.getByLabel('ユーザー名').fill('e2e-admin');
	await page.getByLabel('パスワード').fill('E2eAdminPass1');
	await page.getByRole('button', { name: 'ログイン' }).click();
	await expect(page).toHaveURL(/\/monitor$/);
	await page.route('**/api/trend-notes/query', (route) => {
		const { fromMs, tagIds } = route.request().postDataJSON();
		const tagId = tagIds[0];
		const note = {
			id: String(tagId),
			tagId,
			tagName: '温度',
			timeMs: fromMs,
			endMs: fromMs + 60000,
			text: `脚注の点検記録${tagId}`,
			value: null,
			revision: 1,
			recordedAtMs: fromMs,
			creator: '点検者',
			author: '点検者',
			voided: false,
			canEdit: false
		};
		return route.fulfill({ json: { notes: [note], more: false, canCreate: false } });
	});
});

const start = Date.parse('2025-04-01T00:00:00+09:00');
const hour = 3600000;
const day = 24 * hour;
for (const report of [
	{
		name: '日報',
		path: 'daily',
		query: 'date=2025-04-01',
		period: { date: '2025-04-01' },
		rows: Array.from({ length: 24 }, (_, i) => ({
			localHour: i,
			startMs: start + i * hour,
			endMs: start + (i + 1) * hour
		}))
	},
	{
		name: '月報',
		path: 'monthly',
		query: 'month=2025-04',
		period: { month: '2025-04' },
		rows: Array.from({ length: 30 }, (_, i) => ({
			date: '2025-04-' + String(i + 1).padStart(2, '0'),
			weekday: (2 + i) % 7,
			startMs: start + i * day,
			endMs: start + (i + 1) * day
		}))
	},
	{
		name: '年報',
		path: 'yearly',
		query: 'year=2025',
		period: { fiscalYear: 2025, startMonth: 4 },
		rows: Array.from({ length: 12 }, (_, i) => ({
			year: i < 9 ? 2025 : 2026,
			month: ((i + 3) % 12) + 1,
			startMs: Date.UTC(2025, i + 3, 1, -9),
			endMs: Date.UTC(2025, i + 4, 1, -9)
		}))
	}
]) {
	test(report.name + 'は計算した期間の末尾までのメモを画面・印刷に残す', async ({ page }) => {
		const fromMs = report.rows[0].startMs;
		const toMs = report.rows[report.rows.length - 1].endMs;
		const item = {
			tagId: 42,
			heading: '気温',
			aggregation: 'average',
			unit: null,
			decimals: 1,
			cells: [],
			tail: { max: null, min: null, avg: null, sum: null }
		};
		await page.route('**/api/reports/7/' + report.path + '?*', (route) =>
			route.fulfill({
				json: {
					reportId: 7,
					revision: 1,
					name: report.name + '試験',
					title: '',
					stampLabels: [],
					...report.period,
					fromMs,
					toMs,
					utcOffsetMs: 32400000,
					rows: report.rows,
					pages: [{ heading: null, items: [item] }],
					notes: []
				}
			})
		);
		const query = page.waitForRequest('**/api/trend-notes/query');
		await page.goto('/reports/' + report.path + '?id=7&' + report.query);
		expect((await query).postDataJSON()).toMatchObject({
			tagIds: [42],
			fromMs,
			toMs: toMs - 1,
			forOutput: true
		});
		const note = page.getByText('脚注の点検記録42');
		await expect(note).toBeVisible();
		await page.emulateMedia({ media: 'print' });
		await expect(note).toBeVisible();
		await expect(page.getByRole('button', { name: '再読み込み' })).toBeHidden();
	});
}
