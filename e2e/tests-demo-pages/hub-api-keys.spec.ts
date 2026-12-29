import { expect, test } from '@playwright/test';
import { recordTraffic, SITE } from './helpers';

test('旧キーの権限を確認し、取消・同じキーの切替・失効済みキーの再発行を区別する', async ({
	page,
	baseURL
}) => {
	const traffic = recordTraffic(page, new URL(baseURL!).origin);
	await page.goto(SITE + '/hub/api-keys');
	const recorder = page.getByRole('row').filter({ hasText: 'デモ・記録計' });
	const review = recorder.getByRole('button', { name: '権限を確認' });
	await review.click();
	const dialog = page.getByRole('dialog');
	const upgrade = dialog.getByRole('button', { name: 'このキーを切り替える' });
	const check = dialog.getByRole('checkbox', { name: '新方式の権限と影響を確認しました' });
	await expect(dialog).toContainText('デモ・警報');
	await expect(dialog).toContainText('#1525');
	await expect(upgrade).toBeDisabled();
	await dialog.getByRole('button', { name: 'キャンセル' }).click();
	await expect(recorder).toContainText('旧方式');
	await review.click();
	await check.check();
	await upgrade.click();
	await expect(recorder).toContainText('新方式');
	await expect(page.locator('.key-value')).toHaveCount(0);
	const old = page.getByRole('row').filter({ has: page.getByText('デモ・管理', { exact: true }) });
	await old.getByRole('button', { name: '失効' }).click();
	await page.getByRole('alertdialog').getByRole('button', { name: '失効させる' }).click();
	await expect(old).toContainText('失効済み');
	await old.getByRole('button', { name: '権限を確認' }).click();
	await expect(dialog).toContainText(/追加 [1-9]/);
	await expect(upgrade).toHaveCount(0);
	await check.check();
	await dialog.getByRole('button', { name: '別のキーの発行を準備' }).click();
	await expect(page.getByPlaceholder('MES連携用')).toHaveValue('デモ・管理-更新');
	await expect(page.getByRole('checkbox', { name: /admin/ })).toBeChecked();
	await page.getByRole('button', { name: '発行', exact: true }).click();
	await expect(page.locator('.key-value')).toBeVisible();
	await expect(page.getByRole('row').filter({ hasText: 'デモ・管理-更新' })).toContainText(
		'新方式'
	);
	await expect(old).toContainText('失効済み');
	await expect(old).toContainText('旧方式');
	expect(traffic.forbidden()).toEqual([]);
});
