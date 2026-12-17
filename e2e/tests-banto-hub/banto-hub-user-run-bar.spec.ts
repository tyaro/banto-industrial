/**
 * #1210: ヘッダーの共通運転バー。状態画面以外（`/tags`）から、ヘッダーの「運転」→ 確認 →
 * 状態の表示が変わる →「停止」→ 確認、を実サーバーで確かめる。確認を断ったら何も変わらない
 * こと、状態の表示は押すと状態画面へ移ることも固定する。
 *
 * サービスの組（「サービス運転」「サービス停止」）は Tauri の中だけに出る（ブラウザでは
 * 出ない）。テスト 1 は「出ない」ことを見て、テスト 5 は `__TAURI_INTERNALS__` を模擬して
 * 出した状態の確認の断り・幅ごとのはみ出しを見る。
 *
 * ファイル名は `banto-hub-smoke` より辞書順で後（`banto-hub-auth.ts` の約束）。
 */
import { expect, test, type Page } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { CSRF_HEADERS, ensureLoggedIn, fetchAuthToken } from './banto-hub-auth';

/** ヘッダーの各要素の位置を測る（はみ出し・重なり・右端・状態と停止ボタンが残るか）。 */
async function measureHeader(p: Page) {
	return p.evaluate(() => {
		const rect = (el: Element) => {
			const r = el.getBoundingClientRect();
			return { l: r.left, r: r.right, t: r.top, b: r.bottom };
		};
		const q = (sel: string) => Array.from(document.querySelectorAll(sel));
		const header = document.querySelector('header')!;
		const named: Record<string, Element[]> = {
			state: q('[data-testid="run-bar-state"]'),
			collection: q('[data-testid="run-bar-collection"]'),
			service: q('[data-testid="run-bar-service"]'),
			progress: q('.run-progress'),
			menubar: q('header .menubar'),
			headerButton: q('header > button, header > a, header > .pending-pill')
		};
		const items = Object.entries(named).flatMap(([name, els]) =>
			els.filter((el) => el.getBoundingClientRect().width > 0).map((el) => ({ name, ...rect(el) }))
		);
		// メニューバーの中身（はみ出して見える項目）も対象にする。
		const menuItems = q('header .menubar > *')
			.filter((el) => el.getBoundingClientRect().width > 0)
			.map((el) => ({ name: 'menu-item', ...rect(el) }));
		const all = [...items, ...menuItems];
		const overlaps: string[] = [];
		for (let i = 0; i < all.length; i++) {
			for (let j = i + 1; j < all.length; j++) {
				const a = all[i];
				const b = all[j];
				if (a.name === 'menubar' && b.name === 'menu-item') continue;
				if (a.name === 'menu-item' && b.name === 'menubar') continue;
				const w = Math.min(a.r, b.r) - Math.max(a.l, b.l);
				const h = Math.min(a.b, b.b) - Math.max(a.t, b.t);
				if (w > 1 && h > 1) overlaps.push(`${a.name}/${b.name}`);
			}
		}
		const hr = header.getBoundingClientRect();
		const rightmost = Math.max(...all.map((x) => x.r));
		return {
			docScrollWidth: document.documentElement.scrollWidth,
			viewport: window.innerWidth,
			headerScrollWidth: header.scrollWidth,
			headerClientWidth: header.clientWidth,
			headerRight: hr.right,
			rightmost,
			overlaps,
			stateVisible: named.state.length > 0 && named.state[0].getBoundingClientRect().width > 0,
			collectionVisible: named.collection.length > 0
		};
	});
}

function expectNoBreakage(
	width: number,
	m: Awaited<ReturnType<typeof measureHeader>>,
	opts: { collection: boolean }
): void {
	expect(m.docScrollWidth, `${width}px: 横にはみ出さない`).toBeLessThanOrEqual(m.viewport);
	expect(m.headerScrollWidth, `${width}px: ヘッダーが溢れない`).toBeLessThanOrEqual(
		m.headerClientWidth
	);
	expect(m.overlaps, `${width}px: 要素が重ならない`).toEqual([]);
	expect(m.rightmost, `${width}px: 画面の右に収まる`).toBeLessThanOrEqual(m.viewport);
	expect(m.stateVisible, `${width}px: 状態のアイコンが残る`).toBe(true);
	if (opts.collection) {
		expect(m.collectionVisible, `${width}px: 停止ボタンが残る`).toBe(true);
	}
}

test.describe.serial('banto-hub 共通運転バー (#1210)', () => {
	let page: Page;
	let token: string;

	test.beforeAll(async ({ browser }) => {
		page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
		await page.goto('/login');
		await ensureLoggedIn(page);
		token = await fetchAuthToken(page.request);
		// ほかの spec が運転を残していても、止まった状態から始める（止まっていれば 4xx でよい）。
		await page.request.post('/api/collection/stop', {
			headers: { ...CSRF_HEADERS, Authorization: `Bearer ${token}` }
		});
	});

	test.afterAll(async () => {
		await page.request.post('/api/collection/stop', {
			headers: { ...CSRF_HEADERS, Authorization: `Bearer ${token}` }
		});
		await page.close();
	});

	function bar(p: Page) {
		return p.getByRole('banner').getByTestId('run-bar');
	}

	test('1. 状態画面以外でも、ヘッダーに状態と「運転」が出る（サービスの組は出ない）', async () => {
		await page.goto('/tags');
		await expect(bar(page).getByTestId('run-bar-state')).toContainText('収集停止');
		await expect(bar(page).getByRole('button', { name: '運転', exact: true })).toBeVisible();
		await expect(bar(page).getByRole('button', { name: '停止', exact: true })).toHaveCount(0);
		await expect(bar(page).getByRole('button', { name: /サービス/ })).toHaveCount(0);
	});

	test('2. 「運転」の確認を断ると何も変わらない', async () => {
		await page.goto('/tags');
		const runButton = bar(page).getByRole('button', { name: '運転', exact: true });
		await expect(runButton).toBeVisible();
		let message = '';
		page.once('dialog', (dialog) => {
			message = dialog.message();
			void dialog.dismiss();
		});
		await runButton.click();
		await expect.poll(() => message).toContain('設定どおり収集を開始しますか。');
		await expect(bar(page).getByTestId('run-bar-state')).toContainText('収集停止');
		await expect(runButton).toBeEnabled();
	});

	test('3. 「運転」→ 確認 → 状態が変わり、「停止」→ 確認 → 止まる', async () => {
		await page.goto('/tags');
		page.once('dialog', (dialog) => void dialog.accept());
		await bar(page).getByRole('button', { name: '運転', exact: true }).click();
		await expect(bar(page).getByTestId('run-bar-state')).toContainText('設定どおり運転中');
		const stopButton = bar(page).getByRole('button', { name: '停止', exact: true });
		await expect(stopButton).toBeVisible();
		await expect(bar(page).getByRole('button', { name: '運転', exact: true })).toHaveCount(0);

		let message = '';
		page.once('dialog', (dialog) => {
			message = dialog.message();
			void dialog.accept();
		});
		await stopButton.click();
		await expect.poll(() => message).toContain('収集を停止します。');
		await expect(bar(page).getByTestId('run-bar-state')).toContainText('収集停止');
		await expect(bar(page).getByRole('button', { name: '運転', exact: true })).toBeVisible();
	});

	test('4. 状態の表示を押すと状態画面へ移る', async () => {
		await page.goto('/tags');
		await bar(page).getByTestId('run-bar-state').click();
		await expect(page).toHaveURL(/\/status$/);
		await expect(page.getByRole('heading', { level: 2, name: 'サーバー状態' })).toBeVisible();
		// 状態画面にもヘッダーにも同じ状態が出る（同じ store）。
		await expect(bar(page).getByTestId('run-bar-state')).toContainText('収集停止');
	});

	test('5. サービスのボタンが出た状態（Tauri 模擬）: 確認を断ると invoke されず、幅を変えてもはみ出さない', async ({
		browser
	}) => {
		// 全 PLC シミュレーション運転中にしてから、模擬した Tauri シェルの中で開く。
		await page.request.post('/api/collection/start-all-simulation', {
			headers: { ...CSRF_HEADERS, Authorization: `Bearer ${token}` }
		});
		const shell = await browser.newPage({ viewport: { width: 1280, height: 800 } });
		try {
			await shell.addInitScript(() => {
				const w = window as unknown as Record<string, unknown>;
				const calls: string[] = [];
				w.__invokeLog = calls;
				const callbacks = new Map<number, (ev: unknown) => void>();
				let nextId = 1;
				let listenerIds: number[] = [];
				w.__emitProgress = (payload: unknown) => {
					for (const id of listenerIds) {
						callbacks.get(id)?.({ event: 'host_switch_progress', id, payload });
					}
				};
				w.__TAURI_INTERNALS__ = {
					transformCallback(cb: (ev: unknown) => void) {
						const id = nextId++;
						callbacks.set(id, cb);
						return id;
					},
					unregisterCallback(id: number) {
						callbacks.delete(id);
					},
					convertFileSrc: (p: string) => p,
					async invoke(cmd: string, args?: { handler?: number }) {
						calls.push(cmd);
						if (cmd === 'host_switch_status') {
							return {
								scmState: 'Running',
								autoStart: false,
								canOperate: true,
								view: 'service',
								switching: false
							};
						}
						if (cmd === 'plugin:event|listen') {
							if (args?.handler != null) listenerIds.push(args.handler);
							return nextId++;
						}
						if (cmd === 'plugin:event|unlisten') {
							listenerIds = [];
							return null;
						}
						return null;
					}
				};
				w.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
			});
			await shell.goto('/login');
			await ensureLoggedIn(shell);
			await shell.goto('/tags');
			const shellBar = shell.getByRole('banner').getByTestId('run-bar');
			await expect(shellBar.getByTestId('run-bar-state')).toContainText('全PLCシミュレーション');
			const serviceButton = shellBar.getByTestId('run-bar-service');
			await expect(serviceButton).toHaveText('サービス停止');
			await expect(serviceButton).toBeEnabled();

			// 確認を断ると、シェルの切替は invoke されない。
			let message = '';
			shell.once('dialog', (dialog) => {
				message = dialog.message();
				void dialog.dismiss();
			});
			await serviceButton.click();
			await expect.poll(() => message).not.toBe('');
			const log = await shell.evaluate(
				() => (window as unknown as { __invokeLog: string[] }).__invokeLog
			);
			expect(log).toContain('host_switch_status');
			expect(log).not.toContain('switch_to_desktop');
			expect(log).not.toContain('switch_to_service');

			// 幅ごとに、サービスのボタンと進行の文が出た最悪の状態で、はみ出し・重なりを見る。
			const outDir = path.resolve(
				path.dirname(fileURLToPath(import.meta.url)),
				'..',
				'..',
				'target',
				'hub-run-bar'
			);
			fs.mkdirSync(outDir, { recursive: true });
			const widths = [1280, 1024, 900, 720];
			const longMessage = '設定モードへの切り替えを始めています… サービスを停止しています';
			for (const width of widths) {
				await shell.setViewportSize({ width, height: 800 });
				await shell.evaluate(
					(msg) =>
						(window as unknown as { __emitProgress: (p: unknown) => void }).__emitProgress({
							phase: 'stopping',
							message: msg,
							done: false,
							error: null
						}),
					longMessage
				);
				await expect(shell.locator('.run-progress')).toBeVisible();
				await shell.screenshot({ path: path.join(outDir, `shell-${width}.png`) });
				const m = await measureHeader(shell);
				console.log(`shell-${width}`, JSON.stringify(m));
				expectNoBreakage(width, m, { collection: true });
				// 進行の文を消して（done）次の幅へ。
				await shell.evaluate(() =>
					(window as unknown as { __emitProgress: (p: unknown) => void }).__emitProgress({
						phase: 'done',
						message: '',
						done: true,
						error: null
					})
				);
			}

			// 取得に失敗している間も、長くなった文（⚠ 付き）がサービスのボタンと一緒に収まる。
			await shell.evaluate(() =>
				(window as unknown as { __emitProgress: (p: unknown) => void }).__emitProgress({
					phase: 'done',
					message: '',
					done: true,
					error: null
				})
			);
			await shell.route('**/api/status', (route) => route.fulfill({ status: 500, body: 'down' }));
			const lostState = shellBar.getByTestId('run-bar-state');
			await expect(lostState).toContainText(
				'状態を取得できません（最終確認: 全PLCシミュレーション）',
				{
					timeout: 15_000
				}
			);
			await expect(lostState.locator('.run-icon')).toHaveText('⚠');
			await expect(serviceButton).toBeVisible();
			await expect(shellBar.getByTestId('run-bar-collection')).toHaveCount(0);
			for (const width of widths) {
				await shell.setViewportSize({ width, height: 800 });
				await shell.screenshot({ path: path.join(outDir, `lost-${width}.png`) });
				const m = await measureHeader(shell);
				const clipped = await lostState.evaluate((el) => {
					const label = el.querySelector('.run-label') as HTMLElement | null;
					return label ? { scroll: label.scrollWidth, client: label.clientWidth } : null;
				});
				console.log(`lost-${width}`, JSON.stringify({ ...m, labelClip: clipped }));
				expectNoBreakage(width, m, { collection: false });
				await expect(lostState.locator('.run-icon')).toBeVisible();
			}
			await shell.unroute('**/api/status');
		} finally {
			await shell.close();
		}
	});
});
