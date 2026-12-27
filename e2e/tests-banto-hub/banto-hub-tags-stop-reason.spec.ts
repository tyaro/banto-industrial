/**
 * #1199: 品質の列で、わざと止めているもの（無効・収集の停止）を「不良」と分けて出す
 * （2026-12-27 オーナー決定。画面の表示だけ）。全接続を模擬で始めた収集で、一度良好に
 * なったタグを、収集の停止・タグの無効化・接続の無効化の順に止めて確かめる。
 *
 * 演算タグは参照先が無効になると収集中でも「不良」になるので、故障の側が「不良」のまま
 * であることもここで見る。表・書き込み欄・見張り（`/tags` と `/panel/watch`）が同じ表示。
 */
import { expect, test, type Page, type WebSocketRoute } from '@playwright/test';
import { CSRF_HEADERS, fetchAuthToken, injectAuthToken } from './banto-hub-auth';

const RUN_ID = Date.now();
const PREFIX = `e2e-reason-${RUN_ID}`;
const CONNECTION = `${PREFIX}-plc`;
const GROUP = `${PREFIX}-group`;
const CALC_GROUP = `${PREFIX}-calc`;
const TAG_A = `${PREFIX}-a`;
const TAG_B = `${PREFIX}-b`;
const TAG_CALC = `${PREFIX}-c`;
const TICKET = 'fedcba9876543210fedcba9876543210';
const SHOTS = process.env.STOP_REASON_SHOTS;

test.describe.serial('banto-hub 無効・停止中の品質の表示 (#1199)', () => {
	let page: Page;
	let headers: Record<string, string>;
	let token: string;
	let connectionId: number;
	let groupId: number;
	let calcGroupId: number;
	const tagIds: number[] = [];

	const row = (name: string) =>
		page.getByRole('row').filter({ has: page.getByRole('gridcell', { name, exact: true }) });
	const quality = (name: string) => row(name).getByTestId('tag-quality-cell');
	const watchQuality = (target: Page, name: string) =>
		target.getByTestId('watch-row').filter({ hasText: name }).getByTestId('watch-quality');

	async function post<T>(url: string, data?: unknown): Promise<T> {
		const res = await page.request.post(url, { headers, data });
		expect(res.ok(), await res.text()).toBe(true);
		return (await res.json()) as T;
	}

	const connectionBody = (enabled: boolean) => ({
		name: CONNECTION,
		protocol: 'modbus-tcp',
		enabled,
		simulation: true,
		settings: { host: '127.0.0.1', port: 502, unit_id: 1 }
	});

	// 書き込み欄の現在値を見るため、タグ A は書き込み可にする。
	const tagBody = (name: string, address: string, enabled: boolean) => ({
		name,
		collectionGroupId: groupId,
		address,
		dataType: 'i16',
		unit: null,
		decimals: 0,
		enabled,
		writable: name === TAG_A,
		tagKind: 'plc'
	});

	/** この Hub はロックダウン済みなので、収集中の変更は未適用（202）に積まれる。 */
	async function queue(url: string, data: unknown): Promise<number> {
		const res = await page.request.put(url, { headers, data });
		expect(res.status(), await res.text()).toBe(202);
		return ((await res.json()) as { pending: { id: number } }).pending.id;
	}

	const apply = (pendingId: number) => post(`/api/pending-changes/${pendingId}/apply`);

	async function getJson<T>(url: string): Promise<T> {
		return (await (await page.request.get(url, { headers })).json()) as T;
	}

	async function startCollecting(): Promise<void> {
		await post('/api/collection/start-all-simulation');
	}

	async function setTagEnabled(index: 0 | 1, enabled: boolean): Promise<void> {
		const url = `/api/tags/${tagIds[index]}`;
		const current = await getJson<{ revision: number; unit: string | null }>(url);
		const [name, address] = index === 0 ? [TAG_A, '40001'] : [TAG_B, '40002'];
		await apply(
			await queue(url, {
				...tagBody(name, address, enabled),
				unit: current.unit,
				expectedRevision: current.revision
			})
		);
	}

	/**
	 * 値の WS を、切って戻せる形で実サーバーへ中継する。`badNames` に入れた名前のタグは
	 * 通信異常（`bad`）にして渡す。`cut()` の後の再接続は `restore()` まで開かない。
	 */
	async function cuttableStream(target: Page) {
		const badNames = new Set<string>();
		const sockets: { client: WebSocketRoute; server: WebSocketRoute }[] = [];
		let gate = Promise.resolve();
		let openGate = () => {};
		let waiting = 0;
		await target.routeWebSocket(/\/api\/v1\/stream$/, async (client) => {
			waiting += 1;
			await gate;
			waiting -= 1;
			const server = client.connectToServer();
			sockets.push({ client, server });
			server.onMessage((message) => {
				const frame = JSON.parse(String(message)) as {
					op: string;
					values?: { tag: string; q: string }[];
				};
				for (const value of frame.values ?? []) {
					if ([...badNames].some((name) => value.tag.endsWith(`.${name}`))) value.q = 'bad';
				}
				client.send(JSON.stringify(frame));
			});
		});
		return {
			badNames,
			connected: () => sockets.length,
			waiting: () => waiting,
			async cut() {
				gate = new Promise<void>((resolve) => (openGate = resolve));
				for (const { client, server } of sockets.splice(0)) {
					await server.close();
					await client.close();
				}
			},
			restore: () => openGate()
		};
	}

	/** この画面のタグ一覧の取得を、`release()` まで待たせる。 */
	async function holdTagList(target: Page) {
		let release = () => {};
		const gate = new Promise<void>((resolve) => (release = resolve));
		let requests = 0;
		await target.route(
			(url) => url.pathname === '/api/tags',
			async (route) => {
				requests += 1;
				await gate;
				await route.continue();
			}
		);
		return { requests: () => requests, release: () => release() };
	}

	async function openWatchPanel(): Promise<Page> {
		await page.evaluate(
			({ ticket, token }) => {
				const channel = new BroadcastChannel('banto.auth.panel-session');
				channel.onmessage = (event) => {
					const m = event.data as Record<string, unknown> | null;
					if (m?.type !== 'request' || m.ticket !== ticket) return;
					channel.postMessage({ banto: 'panel-session', v: 1, type: 'session', ticket, token });
				};
			},
			{ ticket: TICKET, token }
		);
		return page.context().newPage();
	}

	async function shot(name: string): Promise<void> {
		if (SHOTS) await page.screenshot({ path: `${SHOTS}-${name}.png` });
	}

	test.beforeAll(async ({ browser }) => {
		// 別の窓を同じ context に開くので、context から作る。
		const context = await browser.newContext({ viewport: { width: 1920, height: 1080 } });
		page = await context.newPage();
		await page.goto('/login');
		token = await fetchAuthToken(page.request);
		await injectAuthToken(page, token);
		headers = { ...CSRF_HEADERS, Authorization: `Bearer ${token}` };

		connectionId = (await post<{ id: number }>('/api/plc-connections', connectionBody(true))).id;
		groupId = (
			await post<{ id: number }>('/api/collection-groups', {
				name: GROUP,
				plcConnectionId: connectionId,
				periodMs: 1000,
				enabled: true
			})
		).id;
		for (const [name, address] of [
			[TAG_A, '40001'],
			[TAG_B, '40002']
		]) {
			tagIds.push((await post<{ id: number }>('/api/tags', tagBody(name, address, true))).id);
		}
		const connections = (await (
			await page.request.get('/api/plc-connections', { headers })
		).json()) as { id: number; name: string }[];
		calcGroupId = (
			await post<{ id: number }>('/api/collection-groups', {
				name: CALC_GROUP,
				plcConnectionId: connections.find((c) => c.name === 'calc')!.id,
				periodMs: 1000,
				enabled: true
			})
		).id;
		tagIds.push(
			(
				await post<{ id: number }>('/api/tags', {
					name: TAG_CALC,
					collectionGroupId: calcGroupId,
					address: '',
					dataType: 'f32',
					decimals: 0,
					enabled: true,
					writable: false,
					tagKind: 'computed',
					expression: `${CONNECTION}.${GROUP}.${TAG_B} * 2`,
					retain: false
				})
			).id
		);
		await startCollecting();
	});

	test.afterAll(async () => {
		await page.request.post('/api/collection/stop', { headers });
		await page.request.put('/api/ui-settings/hub.watch.v1', { headers, data: { value: '' } });
		await page.request.put('/api/ui-settings/hub.dock.v2.tags', { headers, data: { value: '' } });
		for (const id of [...tagIds].reverse())
			await page.request.delete(`/api/tags/${id}`, { headers });
		for (const id of [calcGroupId, groupId])
			await page.request.delete(`/api/collection-groups/${id}`, { headers });
		await page.request.delete(`/api/plc-connections/${connectionId}`, { headers });
		await page.context().close();
	});

	test('1. 収集を止めると「停止中」になる（表・書き込み欄・見張り）', async () => {
		await page.goto('/tags');
		await page.getByPlaceholder('名前・アドレスで検索').fill(PREFIX);
		for (const name of [TAG_A, TAG_B, TAG_CALC]) await expect(quality(name)).toHaveText('良好');
		for (const name of [TAG_B, TAG_A]) {
			await page.getByRole('gridcell', { name, exact: true }).click({ button: 'right' });
			await page.getByRole('menuitem', { name: '見張りに足す' }).click();
		}
		await expect(watchQuality(page, TAG_A)).toHaveText('良好');
		// 書き込み欄は、収集中に開いてから止める（止まった後に開くと現在値の欄が出ない）。
		await page.getByRole('gridcell', { name: TAG_A, exact: true }).click();
		await expect(page.getByTestId('tag-write-current')).toContainText('（良好）');

		await page.request.post('/api/collection/stop', { headers });
		await expect(quality(TAG_A)).toHaveText('停止中');
		await expect(quality(TAG_A)).toHaveAttribute('title', '収集を停止しています');
		await expect(quality(TAG_CALC)).toHaveText('停止中');
		await expect(watchQuality(page, TAG_A)).toHaveText('停止中');
		await expect(page.getByTestId('tag-write-current')).toHaveText('--（停止中）');
		await shot('stopped');
	});

	test('2. 収集中に無効にしたタグは「無効」、参照する演算タグは「不良」のまま', async () => {
		await startCollecting();
		// 書き込み欄を閉じる（開いている間は、ほかの所の変更で一覧を読み直さない）。
		await page.goto('/tags');
		await page.getByPlaceholder('名前・アドレスで検索').fill(PREFIX);
		await expect(quality(TAG_B)).toHaveText('良好');
		await expect(quality(TAG_CALC)).toHaveText('良好');
		const url = `/api/tags/${tagIds[1]}`;
		const current = await getJson<{ revision: number }>(url);
		const pendingId = await queue(url, {
			...tagBody(TAG_B, '40002', false),
			expectedRevision: current.revision
		});
		// 未適用の間、一覧の API は適用前の値のまま（先に「無効」と出さない）。
		expect((await getJson<{ enabled: boolean }>(url)).enabled).toBe(true);
		await apply(pendingId);

		await expect(quality(TAG_B)).toHaveText('無効');
		await expect(quality(TAG_B)).toHaveAttribute('title', 'タグが無効です');
		await expect(quality(TAG_CALC)).toHaveText('不良');
		await expect(quality(TAG_A)).toHaveText('良好');
		await expect(watchQuality(page, TAG_B)).toHaveText('無効');
		await shot('disabled-and-bad');
	});

	test('3. 接続を無効にすると「無効」。別の窓の見張りも同じ表示', async () => {
		const url = `/api/plc-connections/${connectionId}`;
		await apply(await queue(url, connectionBody(false)));
		await expect(quality(TAG_A)).toHaveText('無効');
		await expect(quality(TAG_A)).toHaveAttribute('title', '接続先が無効です');

		// 別の窓（`banto-hub-tags-watch-popout.spec.ts` と同じく、開いた窓の役が切符に答える）。
		await page.evaluate(
			({ ticket, token }) => {
				const channel = new BroadcastChannel('banto.auth.panel-session');
				channel.onmessage = (event) => {
					const m = event.data as Record<string, unknown> | null;
					if (m?.type !== 'request' || m.ticket !== ticket) return;
					channel.postMessage({ banto: 'panel-session', v: 1, type: 'session', ticket, token });
				};
			},
			{ ticket: TICKET, token }
		);
		const panel = await page.context().newPage();
		try {
			await panel.goto(`/panel/watch#panel-session=${TICKET}`);
			await expect(watchQuality(panel, TAG_A)).toHaveText('無効');
			await expect(watchQuality(panel, TAG_A)).toHaveAttribute('title', '接続先が無効です');

			// 接続を戻して収集を止めると、別の窓も状態を読んで「停止中」にする。
			await apply(await queue(url, connectionBody(true)));
			await expect(watchQuality(panel, TAG_A)).toHaveText('良好');
			await page.request.post('/api/collection/stop', { headers });
			await expect(watchQuality(panel, TAG_A)).toHaveText('停止中');
		} finally {
			await panel.close();
		}
	});

	/** TAG_A の単位だけを変えて `config_changed` を起こす（無効の設定は変えない）。 */
	async function changeUnit(unit: string): Promise<void> {
		const url = `/api/tags/${tagIds[0]}`;
		const current = await getJson<{ revision: number }>(url);
		await apply(
			await queue(url, {
				...tagBody(TAG_A, '40001', true),
				unit,
				expectedRevision: current.revision
			})
		);
	}

	test('4. 編集中で一覧の読み直しを保留している間は「無効」と出さない', async () => {
		await startCollecting();
		await page.goto('/tags');
		await page.getByPlaceholder('名前・アドレスで検索').fill(PREFIX);
		await expect(quality(TAG_B)).toHaveText('無効');

		await page.getByRole('gridcell', { name: TAG_A, exact: true }).click();
		await page.getByTestId('tag-write-input').fill('12');
		await changeUnit('mm');
		await expect(page.getByTestId('tag-config-changed')).toBeVisible();
		await expect(quality(TAG_B)).toHaveText('不良');

		await page.getByTestId('tag-config-changed-reload').click();
		await expect(quality(TAG_B)).toHaveText('無効');
	});

	test('5. 別の窓で一覧の読み直しに失敗している間は「無効」と出さず、戻れば出る', async () => {
		await page.evaluate(
			({ ticket, token }) => {
				const channel = new BroadcastChannel('banto.auth.panel-session');
				channel.onmessage = (event) => {
					const m = event.data as Record<string, unknown> | null;
					if (m?.type !== 'request' || m.ticket !== ticket) return;
					channel.postMessage({ banto: 'panel-session', v: 1, type: 'session', ticket, token });
				};
			},
			{ ticket: TICKET, token }
		);
		const panel = await page.context().newPage();
		try {
			await panel.goto(`/panel/watch#panel-session=${TICKET}`);
			await expect(watchQuality(panel, TAG_B)).toHaveText('無効');

			const isTagList = (url: URL) => url.pathname === '/api/tags';
			await panel.route(isTagList, (route) => route.abort());
			await changeUnit('cm');
			await expect(watchQuality(panel, TAG_B)).toHaveText('不良');
			await expect(panel.getByTestId('watch-window-registry-stale')).toBeVisible();

			await panel.unroute(isTagList);
			await expect(watchQuality(panel, TAG_B)).toHaveText('無効', { timeout: 15_000 });
			await expect(panel.getByTestId('watch-window-registry-stale')).toBeHidden();
		} finally {
			await panel.close();
		}
	});

	test('6. WS が切れている間の変更は、再接続して一覧を読み直すまで「無効」と出さない', async () => {
		await startCollecting();
		const tab = await page.context().newPage();
		try {
			await tab.goto('/login');
			await injectAuthToken(tab, token);
			const stream = await cuttableStream(tab);
			await tab.goto('/tags');
			await tab.getByPlaceholder('名前・アドレスで検索').fill(PREFIX);
			const cell = (name: string) =>
				tab
					.getByRole('row')
					.filter({ has: tab.getByRole('gridcell', { name, exact: true }) })
					.getByTestId('tag-quality-cell');
			await expect(cell(TAG_B)).toHaveText('無効');
			await expect(watchQuality(tab, TAG_B)).toHaveText('無効');
			// 表と見張りの 2 本。
			await expect.poll(stream.connected).toBe(2);

			await stream.cut();
			await setTagEnabled(1, true);
			await setTagEnabled(0, false);
			stream.badNames.add(TAG_B);
			const list = await holdTagList(tab);
			await expect.poll(stream.waiting).toBe(2);
			stream.restore();

			await expect.poll(list.requests).toBe(1);
			await expect(cell(TAG_B)).toHaveText('不良');
			await expect(watchQuality(tab, TAG_B)).toHaveText('不良');

			list.release();
			await expect(cell(TAG_A)).toHaveText('無効');
			await expect(cell(TAG_B)).toHaveText('不良');
			await expect(watchQuality(tab, TAG_A)).toHaveText('無効');
			// 2 本が戻っても、読み直しは 1 回。
			expect(list.requests()).toBe(1);
		} finally {
			await tab.close();
		}
	});

	test('7. 別の窓も、WS の再接続で一覧を読み直すまで「無効」と出さない', async () => {
		const panel = await openWatchPanel();
		try {
			const stream = await cuttableStream(panel);
			await panel.goto(`/panel/watch#panel-session=${TICKET}`);
			await expect(watchQuality(panel, TAG_A)).toHaveText('無効');
			await expect(watchQuality(panel, TAG_B)).toHaveText('良好');

			await stream.cut();
			await setTagEnabled(0, true);
			await setTagEnabled(1, false);
			stream.badNames.add(TAG_A);
			const list = await holdTagList(panel);
			await expect.poll(stream.waiting).toBe(1);
			stream.restore();

			await expect.poll(list.requests).toBeGreaterThan(0);
			await expect(watchQuality(panel, TAG_A)).toHaveText('不良');

			list.release();
			await expect(watchQuality(panel, TAG_B)).toHaveText('無効');
			await expect(watchQuality(panel, TAG_A)).toHaveText('不良');
		} finally {
			await panel.close();
		}
	});

	/** 開くのが遅い接続とみなされる時間（画面側の 2 秒）より少し長く待つ。 */
	const SLOW_OPEN_WAIT_MS = 2200;

	test('8. 最初の WS 接続が遅れたら、一覧を読み直すまで「無効」と出さない', async () => {
		const tab = await page.context().newPage();
		try {
			await tab.goto('/login');
			await injectAuthToken(tab, token);
			const stream = await cuttableStream(tab);
			// 門を閉じてから開く（表と見張りの 2 本が、つながらないまま待つ）。
			await stream.cut();
			await tab.goto('/tags');
			await tab.getByPlaceholder('名前・アドレスで検索').fill(PREFIX);
			const cell = (name: string) =>
				tab
					.getByRole('row')
					.filter({ has: tab.getByRole('gridcell', { name, exact: true }) })
					.getByTestId('tag-quality-cell');
			await expect(cell(TAG_B)).toBeVisible();
			await expect.poll(stream.waiting).toBe(2);
			// 前のテストの終わりは A が有効、B が無効。
			await setTagEnabled(1, true);
			await setTagEnabled(0, false);
			stream.badNames.add(TAG_B);
			const list = await holdTagList(tab);
			await tab.waitForTimeout(SLOW_OPEN_WAIT_MS);
			stream.restore();

			await expect.poll(list.requests).toBe(1);
			await expect(cell(TAG_B)).toHaveText('不良');
			await expect(watchQuality(tab, TAG_B)).toHaveText('不良');

			list.release();
			await expect(cell(TAG_A)).toHaveText('無効');
			await expect(cell(TAG_B)).toHaveText('不良');
			await expect(watchQuality(tab, TAG_A)).toHaveText('無効');
		} finally {
			await tab.close();
		}
	});

	test('9. 別の窓も、最初の WS 接続が遅れたら一覧を読み直すまで「無効」と出さない', async () => {
		const panel = await openWatchPanel();
		try {
			const stream = await cuttableStream(panel);
			await stream.cut();
			await panel.goto(`/panel/watch#panel-session=${TICKET}`);
			await expect(watchQuality(panel, TAG_B)).toBeVisible();
			await expect.poll(stream.waiting).toBe(1);
			await setTagEnabled(0, true);
			await setTagEnabled(1, false);
			stream.badNames.add(TAG_A);
			const list = await holdTagList(panel);
			await panel.waitForTimeout(SLOW_OPEN_WAIT_MS);
			stream.restore();

			await expect.poll(list.requests).toBeGreaterThan(0);
			await expect(watchQuality(panel, TAG_A)).toHaveText('不良');

			list.release();
			await expect(watchQuality(panel, TAG_B)).toHaveText('無効');
			await expect(watchQuality(panel, TAG_A)).toHaveText('不良');
		} finally {
			await panel.close();
		}
	});
});
