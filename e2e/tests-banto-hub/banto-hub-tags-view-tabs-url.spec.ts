/**
 * #1179 PR3a（docs/hub/banto-hub-ui-improvement-proposal.md §HUB への当てはめ、
 * 2026-11-17 オーナー決定）の実 DOM 受け入れテスト。タグ登録ページの:
 *
 * - 中央のタブ「タグ一覧」「設定」（「すべて」には「設定」が無い）と、「設定」
 *   タブに埋め込んだ接続先・収集グループのフォーム（配下のグループの一覧から
 *   グループの設定へ移れる）
 * - 選択中の対象とタブの URL（`?target=connection:<id>` / `group:<id>`、
 *   `&tab=settings`）と、再読み込み・戻る・進むでの復元
 * - 存在しない id は「すべて」へ戻して URL を正規化し、案内を出す
 * - 「設定」タブのフォームが未保存のままタブ・ツリーの対象を変える（戻るを含む）
 *   ときの確認と、キャンセルしたときに選択・タブ・URL・入力が元のままであること
 * - 「設定」タブへ移ると右の編集ペインが閉じること（未保存なら確かめる）。対象を
 *   変えるだけならペインは開いたままで、確かめない（入力を失わないため）
 *
 * `banto-hub-tags-*.spec.ts` と同じパターン（別 `describe.serial`、前提データは
 * REST で作る、`simulation: true`）。ファイル名は `smoke` より辞書順で後。
 */
import { expect, test, type Page } from '@playwright/test';
import { CSRF_HEADERS, fetchAuthToken, groupNodeByName, injectAuthToken } from './banto-hub-auth';
import { cleanupFixtures } from './banto-hub-fixture-cleanup';

const CONN = 'e2e-view-tabs-conn';
const GROUP = 'e2e-view-tabs-group';
const TAG = 'e2e-view-tabs-tag';

test.describe.serial('banto-hub タグ登録: 中央のタブと URL の状態 (#1179 PR3a)', () => {
	let page: Page;
	let headers: Record<string, string>;
	let connId: number;
	let groupId: number;

	const connUrl = (): RegExp => new RegExp(`/tags\\?target=connection:${connId}$`);
	const connSettingsUrl = (): RegExp =>
		new RegExp(`/tags\\?target=connection:${connId}&tab=settings$`);
	const groupSettingsUrl = (): RegExp =>
		new RegExp(`/tags\\?target=group:${groupId}&tab=settings$`);

	/** 接続先の行（シミュレーションの接続は名前の後ろに「⚠ SIM」が付く）。 */
	const connNode = (): ReturnType<Page['getByRole']> =>
		page.getByRole('tree').getByRole('treeitem', { name: new RegExp(`^${CONN}( |$)`) });

	const settingsPane = (): ReturnType<Page['getByTestId']> => page.getByTestId('tag-settings-pane');

	/** 次の `window.confirm` を閉じ（キャンセル）、文言を返す。 */
	function dismissNextConfirm(): () => string | null {
		let message: string | null = null;
		page.once('dialog', (dialog) => {
			message = dialog.message();
			void dialog.dismiss();
		});
		return () => message;
	}

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage();
		await page.goto('/login');
		const token = await fetchAuthToken(page.request);
		await injectAuthToken(page, token);
		headers = { ...CSRF_HEADERS, Authorization: `Bearer ${token}` };
		await cleanupFixtures(page.request, headers, {
			groupNames: [GROUP],
			connectionNames: [CONN]
		});

		const connRes = await page.request.post('/api/plc-connections', {
			headers,
			data: {
				name: CONN,
				protocol: 'modbus-tcp',
				enabled: true,
				simulation: true,
				settings: { host: '127.0.0.1', port: 502, unit_id: 1 }
			}
		});
		expect(connRes.ok()).toBe(true);
		connId = ((await connRes.json()) as { id: number }).id;

		const groupRes = await page.request.post('/api/collection-groups', {
			headers,
			data: { name: GROUP, plcConnectionId: connId, periodMs: 1000, enabled: true }
		});
		expect(groupRes.ok()).toBe(true);
		groupId = ((await groupRes.json()) as { id: number }).id;

		const tagRes = await page.request.post('/api/tags', {
			headers,
			data: {
				name: TAG,
				collectionGroupId: groupId,
				address: '40001',
				dataType: 'i16',
				decimals: 0,
				enabled: true,
				writable: false,
				tagKind: 'plc'
			}
		});
		expect(tagRes.ok()).toBe(true);
	});

	test.afterAll(async () => {
		await cleanupFixtures(page.request, headers, {
			groupNames: [GROUP],
			connectionNames: [CONN]
		});
		await page.close();
	});

	test('1. 「すべて」はタブ列なし・接続先を選ぶとタブが出て URL に載る', async () => {
		await page.goto('/tags');
		await expect(page.getByRole('tab', { name: '設定' })).toHaveCount(0);

		await connNode().click();
		await expect(page).toHaveURL(connUrl());
		await expect(page.getByRole('tab', { name: 'タグ一覧' })).toHaveAttribute(
			'aria-selected',
			'true'
		);
		await expect(page.getByRole('tab', { name: '設定' })).toBeVisible();

		await page.getByRole('treeitem', { name: 'すべて', exact: true }).click();
		await expect(page).toHaveURL(/\/tags$/);
		await expect(page.getByRole('tab', { name: '設定' })).toHaveCount(0);
	});

	test('2. 設定タブ: 接続先のフォームと配下のグループ、グループの設定へ移ってもタブを保つ', async () => {
		await page.goto(`/tags?target=connection:${connId}`);
		await page.getByRole('tab', { name: '設定' }).click();
		await expect(page).toHaveURL(connSettingsUrl());
		await expect(settingsPane().getByLabel('名前', { exact: true })).toHaveValue(CONN);

		await settingsPane().getByRole('button', { name: GROUP, exact: true }).click();
		await expect(page).toHaveURL(groupSettingsUrl());
		await expect(page.getByRole('tab', { name: '設定' })).toHaveAttribute('aria-selected', 'true');
		await expect(settingsPane().getByLabel('名前', { exact: true })).toHaveValue(GROUP);

		// 再読み込みで同じ対象とタブに戻る。
		await page.reload();
		await expect(page.getByRole('tab', { name: '設定' })).toHaveAttribute('aria-selected', 'true');
		await expect(settingsPane().getByLabel('名前', { exact: true })).toHaveValue(GROUP);
		await expect(page.getByTestId('tag-tree-selection')).toHaveText(GROUP);
	});

	test('3. 戻る・進むで対象とタブが戻る', async () => {
		await page.goto(`/tags?target=connection:${connId}`);
		await page.getByRole('tab', { name: '設定' }).click();
		await expect(page).toHaveURL(connSettingsUrl());
		await groupNodeByName(page, GROUP).click();
		await expect(page).toHaveURL(groupSettingsUrl());

		await page.goBack();
		await expect(page).toHaveURL(connSettingsUrl());
		await expect(settingsPane().getByLabel('名前', { exact: true })).toHaveValue(CONN);

		await page.goBack();
		await expect(page).toHaveURL(connUrl());
		await expect(page.getByRole('tab', { name: 'タグ一覧' })).toHaveAttribute(
			'aria-selected',
			'true'
		);

		await page.goForward();
		await expect(page).toHaveURL(connSettingsUrl());
		await expect(page.getByRole('tab', { name: '設定' })).toHaveAttribute('aria-selected', 'true');
	});

	test('4. 存在しない id は「すべて」へ戻して URL を直し、案内する', async () => {
		await page.goto('/tags?target=group:2147483647&tab=settings');
		await expect(page).toHaveURL(/\/tags$/);
		await expect(
			page.getByText('指定された接続先・収集グループが見つからないため', { exact: false })
		).toBeVisible();
		await expect(page.getByTestId('tag-tree-selection')).toHaveText('すべて');
		await expect(page.getByRole('tab', { name: '設定' })).toHaveCount(0);
	});

	test('5. 設定タブの未保存: タブ・ツリー・戻るをキャンセルすると、何も変わらない', async () => {
		await page.goto(`/tags?target=connection:${connId}`);
		await page.getByRole('tab', { name: '設定' }).click();
		await settingsPane().getByRole('button', { name: GROUP, exact: true }).click();
		await expect(page).toHaveURL(groupSettingsUrl());
		const nameInput = settingsPane().getByLabel('名前', { exact: true });
		await nameInput.fill(`${GROUP}-edited`);

		// タブ
		let message = dismissNextConfirm();
		await page.getByRole('tab', { name: 'タグ一覧' }).click();
		await expect.poll(message).toBe('変更を破棄しますか？');
		await expect(page.getByRole('tab', { name: '設定' })).toHaveAttribute('aria-selected', 'true');
		await expect(page).toHaveURL(groupSettingsUrl());
		await expect(nameInput).toHaveValue(`${GROUP}-edited`);

		// ツリーの対象
		message = dismissNextConfirm();
		await connNode().click();
		await expect.poll(message).toBe('変更を破棄しますか？');
		await expect(page.getByTestId('tag-tree-selection')).toHaveText(GROUP);
		await expect(groupNodeByName(page, GROUP)).toHaveAttribute('aria-selected', 'true');
		await expect(page).toHaveURL(groupSettingsUrl());
		await expect(nameInput).toHaveValue(`${GROUP}-edited`);

		// 戻る（SvelteKit が取り消して元の項目へ戻す）
		message = dismissNextConfirm();
		await page.evaluate(() => history.back());
		await expect.poll(message).toBe('変更を破棄しますか？');
		await expect(page).toHaveURL(groupSettingsUrl());
		await expect(nameInput).toHaveValue(`${GROUP}-edited`);

		// 受け入れれば移る（入力は捨てる）
		page.once('dialog', (dialog) => void dialog.accept());
		await page.getByRole('tab', { name: 'タグ一覧' }).click();
		await expect(page).toHaveURL(new RegExp(`/tags\\?target=group:${groupId}$`));
		await expect(page.getByRole('tab', { name: 'タグ一覧' })).toHaveAttribute(
			'aria-selected',
			'true'
		);
		await page.getByRole('tab', { name: '設定' }).click();
		await expect(settingsPane().getByLabel('名前', { exact: true })).toHaveValue(GROUP);
	});

	test('6. 右の編集ペイン: 設定タブへ移ると閉じる（未保存なら確かめる）・対象を変えても入力は残る', async () => {
		await page.goto(`/tags?target=group:${groupId}`);
		await page.getByPlaceholder('名前・アドレスで検索').fill(TAG);
		await page.getByRole('gridcell', { name: TAG, exact: true }).click();
		const pane = page.getByRole('complementary', { name: `${TAG} を編集` });
		await expect(pane).toBeVisible();

		// 変更なし: 設定タブへ移ると確認なしで閉じる。
		await page.getByRole('tab', { name: '設定' }).click();
		await expect(pane).toBeHidden();
		await page.getByRole('tab', { name: 'タグ一覧' }).click();

		// 未保存のまま対象を変えても、ペインは非モーダルで入力を失わないので確かめない
		// （#375・#342 段階C の「ツリーで別のグループへ移って式へ挿入する」流れを保つ）。
		await page.getByPlaceholder('名前・アドレスで検索').fill(TAG);
		await page.getByRole('gridcell', { name: TAG, exact: true }).click();
		await expect(pane).toBeVisible();
		await pane.getByLabel('名前').fill(`${TAG}-edited`);
		let dialogShown = false;
		const onDialog = (): void => {
			dialogShown = true;
		};
		page.on('dialog', onDialog);
		await connNode().click();
		await expect(page).toHaveURL(connUrl());
		await expect(pane).toBeVisible();
		await expect(pane.getByLabel('名前')).toHaveValue(`${TAG}-edited`);
		page.off('dialog', onDialog);
		expect(dialogShown).toBe(false);

		// 未保存のまま設定タブへ: キャンセルならタブもペインもそのまま。
		const message = dismissNextConfirm();
		await page.getByRole('tab', { name: '設定' }).click();
		await expect.poll(message).toBe('変更を破棄しますか？');
		await expect(page.getByRole('tab', { name: 'タグ一覧' })).toHaveAttribute(
			'aria-selected',
			'true'
		);
		await expect(page).toHaveURL(connUrl());
		await expect(pane.getByLabel('名前')).toHaveValue(`${TAG}-edited`);

		// 受け入れればペインを閉じて設定タブへ。
		page.once('dialog', (dialog) => void dialog.accept());
		await page.getByRole('tab', { name: '設定' }).click();
		await expect(page).toHaveURL(connSettingsUrl());
		await expect(pane).toBeHidden();
	});

	test('7. 狭幅でツリーを開いたまま同じ対象を「再設定」しても、設定フォームへフォーカスが移る', async () => {
		await page.setViewportSize({ width: 880, height: 800 });
		try {
			// #1253: 狭い表示のツリーは枠（`ThreePaneDock`）の左端の帯から引き出す pane。
			const treePane = page.getByTestId('tag-tree-pane');
			const treeToggle = page.locator('button[data-dock-band-tab="left"]');
			const expectFocusInSettings = async (): Promise<void> => {
				await expect(treePane).toBeHidden();
				await expect
					.poll(() =>
						page.evaluate(() => {
							const host = document.querySelector('[data-testid="tag-settings-pane"]');
							const active = document.activeElement;
							return !!host && !!active && host.contains(active);
						})
					)
					.toBe(true);
			};

			// グループ
			await page.goto(`/tags?target=group:${groupId}&tab=settings`);
			await expect(settingsPane()).toBeVisible();
			await treeToggle.click();
			await expect(treePane).toBeVisible();
			await groupNodeByName(page, GROUP).click({ button: 'right' });
			await page.getByRole('menuitem', { name: '収集グループを再設定', exact: true }).click();
			await expectFocusInSettings();
			await expect(page.getByRole('dialog')).toHaveCount(0);

			// 接続先
			await page.goto(`/tags?target=connection:${connId}&tab=settings`);
			await expect(settingsPane()).toBeVisible();
			await treeToggle.click();
			await expect(treePane).toBeVisible();
			await connNode().click({ button: 'right' });
			await page.getByRole('menuitem', { name: '接続を再設定', exact: true }).click();
			await expectFocusInSettings();
			await expect(page.getByRole('dialog')).toHaveCount(0);
		} finally {
			await page.setViewportSize({ width: 1280, height: 720 });
		}
	});

	test('8. 予約の仮想接続（calc）の設定タブは接続先のフォームだけ読み取り専用で、グループの追加は出る', async () => {
		const res = await page.request.get('/api/plc-connections', { headers });
		expect(res.ok()).toBe(true);
		const calc = ((await res.json()) as { id: number; name: string }[]).find(
			(c) => c.name === 'calc'
		);
		expect(calc).toBeTruthy();

		await page.goto(`/tags?target=connection:${calc!.id}&tab=settings`);
		const pane = settingsPane();
		await expect(pane).toBeVisible();
		await expect(pane.getByRole('button', { name: '収集グループを追加' })).toBeVisible();
		await expect(pane.getByRole('button', { name: /^(保存|削除)/ })).toHaveCount(0);
		const inputs = pane.locator('input:not([type="hidden"]), select, textarea');
		expect(await inputs.count()).toBeGreaterThan(0);
		for (const input of await inputs.all()) {
			await expect(input).toBeDisabled();
		}
	});

	test('9. 外部公開の停止はキャンセルでき、確定すると保存され MQTT の削除待ちを区別する', async () => {
		const path = '/api/collection-groups/' + groupId + '/publication';
		let puts = 0;
		await page.route(path, async (route) => {
			const updating = route.request().method() === 'PUT';
			if (updating) puts++;
			const response = await route.fetch();
			if (updating && response.ok()) {
				// 設定の保存は実サーバーに通し、接続先変更後の保持値の削除待ちだけを模擬する。
				await route.fulfill({
					response,
					json: {
						...(await response.json()),
						mqttRetainedDeletionCount: 2,
						mqttRetainedUnavailableCount: 1
					}
				});
			} else await route.fulfill({ response });
		});
		try {
			await page.goto('/tags?target=group:' + groupId + '&tab=settings');
			const panel = page.getByRole('region', { name: '外部公開' });
			await expect(panel.getByRole('switch')).toHaveCount(5);
			const mqtt = panel.getByRole('switch', { name: 'MQTT の公開' });
			await expect(mqtt).toBeChecked();
			await mqtt.click();
			const dialog = page.getByRole('alertdialog', { name: 'MQTT の公開を停止しますか？' });
			await expect(dialog).toContainText('タグ 1 件（書込み可 0 件）');
			await expect(dialog).toContainText('経路全体の利用状況');
			await dialog.getByRole('button', { name: 'キャンセル' }).click();
			await expect(dialog).toBeHidden();
			await expect(mqtt).toBeChecked();
			expect(puts).toBe(0);
			await mqtt.click();
			await dialog.getByRole('button', { name: '公開を停止' }).click();
			await expect(mqtt).not.toBeChecked();
			await expect(panel).toContainText('保持値の削除待ち 2 件');
			await expect(panel).toContainText('うち 1 件');
			expect(puts).toBe(1);
			const stored = await page.request.get(path, { headers });
			expect(await stored.json()).toMatchObject({
				configured: { mqtt: false, rest: true, grpc: true, mcp: true, opcua: true }
			});
		} finally {
			await page.unroute(path);
		}
	});
});
