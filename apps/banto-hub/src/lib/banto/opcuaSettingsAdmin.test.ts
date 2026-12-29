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
	revision
});

const respond = (status: number, body: unknown) =>
	vi.fn<typeof fetch>(async () => new Response(JSON.stringify(body), { status }));

describe('OPC UA の設定の版の照合（#1017）', () => {
	afterEach(() => vi.unstubAllGlobals());

	it('読み込みはキャッシュを使わず、保存は読んだ版を If-Match で送る', async () => {
		const fetchMock = respond(200, settings('abc'));
		vi.stubGlobal('fetch', fetchMock);

		expect((await getOpcUaSettings()).revision).toBe('abc');
		await saveOpcUaSettings(settings('abc'), 'abc');

		const [get, put] = fetchMock.mock.calls.map(([, init]) => init!);
		expect(get.cache).toBe('no-store');
		expect(get.headers).not.toHaveProperty('If-Match');
		expect(put.headers).toMatchObject({ 'If-Match': '"abc"' });
	});

	it('412 opcua_settings_changed は専用のエラー、ほかはサーバーの文', async () => {
		vi.stubGlobal('fetch', respond(412, { error: 'opcua_settings_changed', message: '変更' }));
		await expect(saveOpcUaSettings(settings('a'), 'a')).rejects.toBeInstanceOf(
			OpcUaSettingsChangedError
		);

		vi.stubGlobal('fetch', respond(412, { error: 'invalid_etag', message: '版の形' }));
		const error = await saveOpcUaSettings(settings('a'), 'a').catch((e: unknown) => e);
		expect(error).not.toBeInstanceOf(OpcUaSettingsChangedError);
		expect(error).toHaveProperty('message', '版の形');
	});

	it('保存に成功したら応答の版を使い、断られたら版を変えない', async () => {
		const save = vi
			.fn()
			.mockResolvedValueOnce(settings('v2'))
			.mockRejectedValueOnce(new OpcUaSettingsChangedError())
			.mockResolvedValueOnce(settings('v3'));
		const session = new OpcUaSettingsSession({ get: async () => settings('v1'), save });
		expect(await session.save(settings('v1'))).toBeNull();

		await session.load();
		await session.save(settings('v1'));
		await expect(session.save(settings('v1'))).rejects.toBeInstanceOf(OpcUaSettingsChangedError);
		await session.save(settings('v1'));

		expect(save.mock.calls.map(([, revision]) => revision)).toEqual(['v1', 'v2', 'v2']);
	});

	it('読み直しに失敗したら古い版のまま', async () => {
		const get = vi
			.fn()
			.mockResolvedValueOnce(settings('v1'))
			.mockRejectedValueOnce(new Error('offline'));
		const save = vi.fn().mockResolvedValue(settings('v2'));
		const session = new OpcUaSettingsSession({ get, save });
		await session.load();
		await expect(session.load()).rejects.toThrow('offline');
		await session.save(settings('v1'));
		expect(save.mock.calls[0][1]).toBe('v1');
	});

	it('読み込みと保存を重ねない', async () => {
		let finishSave!: (value: LoadedOpcUaSettings) => void;
		const get = vi.fn(async () => settings('v1'));
		const save = vi.fn(() => new Promise<LoadedOpcUaSettings>((resolve) => (finishSave = resolve)));
		const session = new OpcUaSettingsSession({ get, save });

		const [first, second] = [session.load(), session.load()];
		expect(await session.save(settings('v1'))).toBeNull();
		await Promise.all([first, second]);
		expect(get).toHaveBeenCalledTimes(1);

		const saving = session.save(settings('v1'));
		expect(await session.save(settings('v1'))).toBeNull();
		expect(await session.load()).toBeNull();
		finishSave(settings('v2'));
		await saving;
		expect(save).toHaveBeenCalledTimes(1);
		expect(get).toHaveBeenCalledTimes(1);
	});
});
