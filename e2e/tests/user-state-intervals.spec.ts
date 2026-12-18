// 正本からの一巡は user-simulator-roundtrip。ここでは端数・欠測・ページ境界を固定する。
import { expect, test } from '@playwright/test';

test('状態区間で不明と停止を区別し、入力変更時には前の結果を残さない', async ({ page }) => {
	await page.goto('/login');
	await page.getByLabel('ユーザー名').fill('e2e-admin');
	await page.getByLabel('パスワード').fill('E2eAdminPass1');
	await page.getByRole('button', { name: 'ログイン' }).click();
	await expect(page).toHaveURL(/\/monitor$/);
	await page.route('**/api/tags', (route) =>
		route.fulfill({
			json: [
				{ id: 7, name: '運転信号', enabled: true, dataType: 'bit' },
				{ id: 8, name: '温度', enabled: true, dataType: 'f32' }
			]
		})
	);
	let count = 0;
	await page.route('**/api/collect/state-intervals?*', (route) => {
		const params = new URL(route.request().url()).searchParams;
		const fromMs = Number(params.get('fromMs'));
		const toMs = Number(params.get('toMs'));
		count++;
		if (count > 1) return route.fulfill({ json: { state: 'unavailable' } });
		const intervals = Array.from({ length: 51 }, (_, i) => ({
			fromMs: fromMs + i,
			toMs: fromMs + i + 1,
			value: i === 50 ? null : i % 2,
			durationMs: 1
		}));
		return route.fulfill({
			json: {
				state: 'ready',
				data: {
					fromMs,
					toMs,
					simulation: true,
					intervals,
					totals: [
						{ value: 0, durationMs: 25 },
						{ value: 1, durationMs: 25 }
					],
					runningMs: 25,
					stoppedMs: 25,
					unknownMs: 1
				}
			}
		});
	});
	await page.goto('/historical');
	await page.getByRole('button', { name: '状態区間・稼働時間' }).click();
	const area = page.getByRole('region', { name: '状態区間・稼働時間' });
	const tags = area.getByRole('combobox', { name: '記録タグ' });
	await tags.selectOption('7');
	await expect(tags.locator('option')).toHaveCount(2);
	await area.getByLabel('開始').fill('2026-04-30T23:59:59.950');
	await area.getByLabel('終了（含まない）').fill('2026-05-01T00:00:00.001');
	const submit = area.getByRole('button', { name: '集計する' });
	const request = page.waitForRequest('**/api/collect/state-intervals?*');
	await submit.click();
	const params = new URL((await request).url()).searchParams;
	expect(params.get('tagId')).toBe('7');
	expect(params.get('runningValues')).toBe('1');
	expect(Number(params.get('toMs')) - Number(params.get('fromMs'))).toBe(51);
	await expect(area.getByText(/現在の接続設定はシミュレーション/)).toBeVisible();
	const table = area.getByRole('table', { name: '状態区間' });
	await expect(table.locator('tbody tr')).toHaveCount(50);
	await expect(table.locator('tbody tr').first()).toContainText('停止');
	await area.getByRole('button', { name: '状態区間の次のページ' }).click();
	await expect(table.locator('tbody tr')).toHaveCount(1);
	await expect(table).toContainText('不明');
	await expect(table).toContainText('2026-05-01 00:00:00.001');
	const values = area.getByLabel('運転値（カンマ区切り）');
	await values.fill('1,');
	await expect(table).toHaveCount(0);
	await submit.click();
	await expect(area.getByRole('alert')).toContainText('整数');
	expect(count).toBe(1);
	await values.fill('0');
	await submit.click();
	await expect(area.getByRole('alert')).toContainText('読み出せません');
	await expect(table).toHaveCount(0);
	await page.getByRole('button', { name: 'トレンドに戻る' }).click();
	await expect(area).toHaveCount(0);
});
