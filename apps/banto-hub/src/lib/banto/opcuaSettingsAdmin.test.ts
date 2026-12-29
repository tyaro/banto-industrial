import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('./setup', () => ({ CSRF_HEADER: { 'X-Banto-Client': 'banto' } }));
vi.mock('@banto/admin-core', () => ({
	getAuthProvider: () => ({ getToken: () => 'test-token' }),
	ProviderError: class ProviderError extends Error {
		constructor(body: { message: string }) {
			super(body.message);
		}
	}
}));

import {
	getOpcUaSettings,
	OpcUaSaveUnconfirmedError,
	OpcUaSettingsChangedError,
	OpcUaSettingsSession,
	saveOpcUaSettings,
	type LoadedOpcUaSettings
} from './opcuaSettingsAdmin';

const settings = (revision: string, port = 4840): LoadedOpcUaSettings => ({
	enabled: false,
	bind: '127.0.0.1',
	port,
	endpointPath: '/',
	namespaceUri: 'urn:banto:opcua:tags',
	advertisedHost: null,
	secureEndpoint: true,
	signOnlyEndpoint: false,
	plainEndpoint: false,
	requireApiKey: false,
	revision
});

/** 正しい形の版（16 進 64 桁）。 */
const [V1, V2, V3] = ['1', '2', '3'].map((c) => c.repeat(64));

const respond = (status: number, body: unknown) =>
	vi.fn<typeof fetch>(async () => new Response(JSON.stringify(body), { status }));

describe('OPC UA の設定の版の照合（#1017）', () => {
	afterEach(() => vi.unstubAllGlobals());

	it('読み込みはキャッシュを使わず、保存は読んだ版を If-Match で送る', async () => {
		const fetchMock = respond(200, settings(V1));
		vi.stubGlobal('fetch', fetchMock);

		expect((await getOpcUaSettings()).revision).toBe(V1);
		await saveOpcUaSettings(settings(V1), V1);

		const [get, put] = fetchMock.mock.calls.map(([, init]) => init!);
		expect(get.cache).toBe('no-store');
		expect(get.headers).not.toHaveProperty('If-Match');
		expect(put.headers).toMatchObject({ 'If-Match': `"${V1}"` });
	});

	it('読み込んだ requireApiKey: true は、保存の本文にそのまま入る', async () => {
		const fetchMock = respond(200, { ...settings(V1), requireApiKey: true });
		vi.stubGlobal('fetch', fetchMock);
		const session = new OpcUaSettingsSession();

		const loaded = await session.load();
		await session.save(loaded!);

		const body = JSON.parse(fetchMock.mock.calls[1][1]!.body as string);
		expect(body.requireApiKey).toBe(true);
	});

	it('412 opcua_settings_changed は専用のエラー、ほかはサーバーの文', async () => {
		vi.stubGlobal('fetch', respond(412, { error: 'opcua_settings_changed', message: '変更' }));
		await expect(saveOpcUaSettings(settings(V1), V1)).rejects.toBeInstanceOf(
			OpcUaSettingsChangedError
		);

		vi.stubGlobal('fetch', respond(412, { error: 'invalid_etag', message: '版の形' }));
		const error = await saveOpcUaSettings(settings(V1), V1).catch((e: unknown) => e);
		expect(error).not.toBeInstanceOf(OpcUaSettingsChangedError);
		expect(error).toHaveProperty('message', '版の形');
	});

	it('保存に成功したら応答の版を使い、断られたら版を変えない', async () => {
		const save = vi
			.fn()
			.mockResolvedValueOnce(settings(V2))
			.mockRejectedValueOnce(new OpcUaSettingsChangedError())
			.mockResolvedValueOnce(settings(V3));
		const session = new OpcUaSettingsSession({ get: async () => settings(V1), save });
		expect(await session.save(settings(V1))).toBeNull();

		await session.load();
		await session.save(settings(V1));
		await expect(session.save(settings(V1))).rejects.toBeInstanceOf(OpcUaSettingsChangedError);
		await session.save(settings(V1));

		expect(save.mock.calls.map(([, revision]) => revision)).toEqual([V1, V2, V2]);
	});

	it('読み直しに失敗したら古い版のまま', async () => {
		const get = vi
			.fn()
			.mockResolvedValueOnce(settings(V1))
			.mockRejectedValueOnce(new Error('offline'));
		const save = vi.fn().mockResolvedValue(settings(V2));
		const session = new OpcUaSettingsSession({ get, save });
		await session.load();
		await expect(session.load()).rejects.toThrow('offline');
		await session.save(settings(V1));
		expect(save.mock.calls[0][1]).toBe(V1);
	});

	it('読み込みと保存を重ねない', async () => {
		let finishSave!: (value: LoadedOpcUaSettings) => void;
		const get = vi.fn(async () => settings(V1));
		const save = vi.fn(() => new Promise<LoadedOpcUaSettings>((resolve) => (finishSave = resolve)));
		const session = new OpcUaSettingsSession({ get, save });

		const [first, second] = [session.load(), session.load()];
		expect(await session.save(settings(V1))).toBeNull();
		await Promise.all([first, second]);
		expect(get).toHaveBeenCalledTimes(1);

		const saving = session.save(settings(V1));
		expect(await session.save(settings(V1))).toBeNull();
		expect(await session.load()).toBeNull();
		finishSave(settings(V2));
		await saving;
		expect(save).toHaveBeenCalledTimes(1);
		expect(get).toHaveBeenCalledTimes(1);
	});

	const BAD_REVISIONS = [undefined, '', 'A'.repeat(64), 'a'.repeat(63)];

	it.each(BAD_REVISIONS)('版 %j の応答は読み込みの失敗で、保存を送らない', async (revision) => {
		const fetchMock = respond(200, { ...settings(V1), revision });
		vi.stubGlobal('fetch', fetchMock);
		const session = new OpcUaSettingsSession();

		await expect(session.load()).rejects.toThrow('設定の版がありません');
		expect(await session.save(settings(V1))).toBeNull();
		expect(fetchMock.mock.calls.filter(([, init]) => init!.method === 'PUT')).toHaveLength(0);
	});

	it.each(BAD_REVISIONS)('版 %j では直接呼んでも PUT を送らない', async (revision) => {
		const fetchMock = respond(200, settings(V1));
		vi.stubGlobal('fetch', fetchMock);
		await expect(saveOpcUaSettings(settings(V1), revision as string)).rejects.toThrow(
			'設定の版がありません'
		);
		expect(fetchMock).not.toHaveBeenCalled();
	});

	it('読み直しで版が無ければ、前の版を保つ', async () => {
		const get = vi.fn().mockResolvedValueOnce(settings(V1)).mockResolvedValueOnce(settings(''));
		const save = vi.fn().mockResolvedValue(settings(V2));
		const session = new OpcUaSettingsSession({ get, save });
		await session.load();
		await expect(session.load()).rejects.toThrow('設定の版がありません');
		await session.save(settings(V1));
		expect(save.mock.calls[0][1]).toBe(V1);
	});

	it('保存の応答に版が無ければ成功扱いで、読み直すまで次を送らない', async () => {
		const save = vi.fn().mockResolvedValueOnce(settings('')).mockResolvedValue(settings(V3));
		const get = vi.fn().mockResolvedValueOnce(settings(V1)).mockResolvedValue(settings(V2));
		const session = new OpcUaSettingsSession({ get, save });
		await session.load();

		await expect(session.save(settings(V1))).resolves.toHaveProperty('revision', '');
		expect(await session.save(settings(V1))).toBeNull();
		expect(save).toHaveBeenCalledTimes(1);

		await session.load();
		await session.save(settings(V1));
		expect(save.mock.calls[1][1]).toBe(V2);
	});

	it.each<[string, () => Promise<Response>]>([
		['接続断', () => Promise.reject(new TypeError('offline'))],
		['壊れた本文', async () => new Response('{', { status: 200 })],
		['null の本文', async () => new Response('null', { status: 200 })],
		['配列の本文', async () => new Response('[]', { status: 200 })],
		['空のオブジェクト', async () => new Response('{}', { status: 200 })],
		...Object.entries({
			enabled: 'true',
			port: '4840',
			bind: null,
			endpointPath: 1,
			namespaceUri: null,
			secureEndpoint: 'false',
			signOnlyEndpoint: null,
			plainEndpoint: 0,
			requireApiKey: 'true',
			advertisedHost: 1
		}).map(([key, value]): [string, () => Promise<Response>] => [
			`${key} の型違い`,
			async () => new Response(JSON.stringify({ ...settings(V2), [key]: value }))
		]),
		[
			'requireApiKey が無い',
			async () => new Response(JSON.stringify({ ...settings(V2), requireApiKey: undefined }))
		],
		['504 の HTML', async () => new Response('<html></html>', { status: 504 })]
	])('保存の結果が分からない（%s）ときは、読み直しまで送らない', async (_name, reply) => {
		const fetchMock = vi.fn<typeof fetch>(reply);
		vi.stubGlobal('fetch', fetchMock);
		const get = vi.fn(async () => settings(V1));
		const session = new OpcUaSettingsSession({ get, save: saveOpcUaSettings });
		await session.load();

		await expect(session.save(settings(V1))).rejects.toBeInstanceOf(OpcUaSaveUnconfirmedError);
		expect(await session.save(settings(V1))).toBeNull();
		expect(fetchMock).toHaveBeenCalledTimes(1);

		await session.load();
		await expect(session.save(settings(V1))).rejects.toBeInstanceOf(OpcUaSaveUnconfirmedError);
		expect(fetchMock).toHaveBeenCalledTimes(2);
	});

	it.each([
		[500, { kind: 'storage', message: '書けません' }],
		[503, { error: 'unavailable', message: '停止中' }]
	])('%i は結果不明で、Hub の文を添える', async (status, body) => {
		const fetchMock = respond(status, body);
		vi.stubGlobal('fetch', fetchMock);
		const session = new OpcUaSettingsSession({
			get: async () => settings(V1),
			save: saveOpcUaSettings
		});
		await session.load();
		const error = await session.save(settings(V1)).catch((e: unknown) => e);
		expect(error).toBeInstanceOf(OpcUaSaveUnconfirmedError);
		expect(error).toHaveProperty('message', expect.stringContaining(`（${body.message}）`));
		expect(await session.save(settings(V1))).toBeNull();
		expect(fetchMock).toHaveBeenCalledTimes(1);
	});

	it.each([
		[412, { error: 'opcua_settings_changed', message: '変更' }],
		[422, { kind: 'validation', message: '不正' }],
		[428, { error: 'precondition_required', message: '版が必要' }]
	])('サーバーが %i で断ったときは版を保つ', async (status, body) => {
		const fetchMock = respond(status, body);
		vi.stubGlobal('fetch', fetchMock);
		const session = new OpcUaSettingsSession({
			get: async () => settings(V1),
			save: saveOpcUaSettings
		});
		await session.load();
		await expect(session.save(settings(V1))).rejects.toThrow();
		await expect(session.save(settings(V1))).rejects.toThrow();
		expect(fetchMock).toHaveBeenCalledTimes(2);
		expect(fetchMock.mock.calls[1][1]!.headers).toMatchObject({ 'If-Match': `"${V1}"` });
	});

	it('版を確認しない読み取り（タグ画面）は、版が無くても読める', async () => {
		vi.stubGlobal('fetch', respond(200, { ...settings(V1), revision: undefined }));
		await expect(getOpcUaSettings()).resolves.toHaveProperty('namespaceUri');
	});
});
